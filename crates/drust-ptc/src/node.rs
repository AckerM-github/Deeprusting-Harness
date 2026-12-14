//! 用本机 node 子进程执行程序的默认 [`CodeRunner`](crate::CodeRunner)。
//!
//! 每次 `run` 把程序写进临时 `.js` 文件，用 `node --eval <内置 harness> <文件>`
//! 启动子进程：程序里的工具调用以行 JSON 写到子进程 stdout，宿主执行后把结果写回
//! 子进程 stdin；结束行 `{ "done": true, ... }` 表示程序跑完。stderr 由后台任务
//! 收集末尾 4 KiB，只在失败时进入错误文本；超时或取消由调用方 drop future 时
//! `kill_on_drop` 杀掉子进程。
//!
//! 不负责沙箱：程序是在本机 node 里跑的真实代码，能力边界只来自「程序能调哪些
//! 工具」的白名单；路径/进程级隔离仍由外层工具与沙箱决定。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStderr, ChildStdin, Command};
use tokio::time::timeout;

use crate::bridge::ToolBridge;
use crate::error::{PtcError, Result};
use crate::executor::{CodeResult, CodeRunner};

// 失败报告里保留的子进程 stderr 末尾字节数。
const STDERR_TAIL_LIMIT: usize = 4 * 1024;
// node 子进程自己的总时限；PtcExecutor 的时限通常更小，两者取先到者。
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
// 收完结束行后等进程自行退出的宽限；超时就 kill。
const EXIT_GRACE: Duration = Duration::from_secs(2);

// 内置 harness：以 --eval 运行，process.argv[1] 是用户程序文件路径。
// stdout 只允许行 JSON；工具的调用/回灌协议都在这里，换行以内联 \\n 表示。
const HARNESS: &str = r#"
'use strict';
const fs = require('fs');
const readline = require('readline');

// 宿主传入的用户程序文件；stdout 是独占控制通道，只写 JSON 行。
const source = fs.readFileSync(process.argv[1], 'utf8');
const lines = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
let seq = 0;
let finished = false;
const pending = new Map();
const logs = [];

function finish(output, error) {
  if (finished) return;
  finished = true;
  const payload = { done: true, output: output };
  if (error) payload.error = error;
  // 在写回调里退出：Windows 上管道 stdout 是异步的，直接 exit 可能截断结束行。
  process.stdout.write(JSON.stringify(payload) + '\n', () => process.exit(0));
  setTimeout(() => process.exit(0), 1000).unref();
}

lines.on('line', (line) => {
  const text = line.trim();
  if (!text) return;
  let message;
  try { message = JSON.parse(text); } catch (err) { return; }
  const waiter = pending.get(message.id);
  if (!waiter) return;
  pending.delete(message.id);
  const content = typeof message.content === 'string' ? message.content : JSON.stringify(message.content);
  if (message.ok) waiter.resolve(content);
  else waiter.reject(new Error(content));
});

function callTool(name, args) {
  const id = 'tool-' + (++seq);
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve: resolve, reject: reject });
    process.stdout.write(JSON.stringify({ call: 'tool', id: id, name: name, arguments: args === undefined ? {} : args }) + '\n');
  });
}

const tools = { call: callTool, invoke: callTool };

function record(value) {
  return typeof value === 'string' ? value : JSON.stringify(value);
}
const capture = (...args) => { logs.push(args.map(record).join(' ')); };
const shimConsole = { log: capture, info: capture, warn: capture, error: capture, debug: capture };

(async () => {
  try {
    const program = new AsyncFunction('tools', 'console', source);
    const value = await program(tools, shimConsole);
    const output = value === undefined ? logs.join('\n') : record(value);
    finish(output, null);
  } catch (err) {
    finish(logs.join('\n'), String((err && err.stack) || err));
  }
})();
"#;

/// 环形缓冲，保存子进程最近的 stderr 字节。
#[derive(Debug, Default)]
struct StderrTail {
    bytes: VecDeque<u8>,
}

impl StderrTail {
    // 追加 chunk，超出上限的旧字节被丢弃。
    fn push(&mut self, chunk: &[u8]) {
        if chunk.len() >= STDERR_TAIL_LIMIT {
            self.bytes.clear();
            self.bytes
                .extend(chunk[chunk.len() - STDERR_TAIL_LIMIT..].iter().copied());
            return;
        }
        let overflow = (self.bytes.len() + chunk.len()).saturating_sub(STDERR_TAIL_LIMIT);
        for _ in 0..overflow {
            self.bytes.pop_front();
        }
        self.bytes.extend(chunk.iter().copied());
    }

    // 把缓冲字节按 UTF-8 有损解码成字符串。
    fn text(&self) -> String {
        let (front, back) = self.bytes.as_slices();
        let mut bytes = Vec::with_capacity(self.bytes.len());
        bytes.extend_from_slice(front);
        bytes.extend_from_slice(back);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// 默认 `CodeRunner`：用本机 node 子进程跑程序，stdin/stdout 走行 JSON 协议。
///
/// 构造时探测一次 node；探测不到不会报错，`run` 时返回
/// [`PtcError::NodeUnavailable`]。`with_timeout` 是子进程自己的总时限
/// （[`PtcExecutor`](crate::PtcExecutor) 的时限通常更小，两者取先到者）。
pub struct NodeRunner {
    node: Option<PathBuf>,
    timeout: Duration,
}

impl NodeRunner {
    /// 自动探测 node（PATH，其次 `%ProgramFiles%\nodejs\node.exe`）。
    pub fn new() -> Self {
        Self {
            node: discover_node(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// 使用指定的 node 可执行文件；不检查它是否存在，缺失会在 `run` 时暴露。
    pub fn with_node(node: impl Into<PathBuf>) -> Self {
        Self {
            node: Some(node.into()),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// 显式构造“没有 node”的运行器（测试/诊断）：`run` 必然返回
    /// [`PtcError::NodeUnavailable`]，不依赖本机是否装了 node。
    pub fn without_node() -> Self {
        Self {
            node: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// 探测到的 node 路径。
    pub fn node_path(&self) -> Option<&Path> {
        self.node.as_deref()
    }

    /// 覆盖子进程总时限。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl Default for NodeRunner {
    fn default() -> Self {
        Self::new()
    }
}

/// 在 PATH 里找 `node`（`node.exe` 优先），再兜底 `%ProgramFiles%\nodejs\node.exe`。
pub fn discover_node() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in ["node.exe", "node"] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    let program_files = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    let candidate = program_files.join("nodejs").join("node.exe");
    candidate.is_file().then_some(candidate)
}

#[async_trait]
impl CodeRunner for NodeRunner {
    async fn run(&self, code: &str, bridge: Arc<dyn ToolBridge>) -> Result<CodeResult> {
        let node = self.node.as_ref().ok_or(PtcError::NodeUnavailable)?;
        // 程序走临时文件而不是 --eval 参数：Windows 命令行上限约 32 KiB。
        let program = tempfile::Builder::new()
            .prefix("drust-ptc-")
            .suffix(".js")
            .tempfile()
            .map_err(|err| PtcError::Io(format!("create program file: {err}")))?;
        std::fs::write(program.path(), code)
            .map_err(|err| PtcError::Io(format!("write program file: {err}")))?;
        let mut child = Command::new(node)
            .arg("--eval")
            .arg(HARNESS)
            .arg(program.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| PtcError::Io(format!("spawn node: {err}")))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| PtcError::Protocol("node has no stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PtcError::Protocol("node has no stdout pipe".into()))?;
        let stderr = capture_stderr(child.stderr.take());
        let deadline = Instant::now() + self.timeout;
        let mut lines = BufReader::new(stdout).lines();
        let mut tool_calls = 0usize;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let _ = child.kill().await;
                return Err(PtcError::Timeout(self.timeout.as_millis() as u64));
            }
            let line = match timeout(remaining, lines.next_line()).await {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => {
                    // 没有结束行就 EOF：把退出码与 stderr 尾部带进错误，便于定位。
                    let status = match timeout(EXIT_GRACE, child.wait()).await {
                        Ok(Ok(status)) => Some(status),
                        Ok(Err(_)) | Err(_) => {
                            let _ = child.kill().await;
                            None
                        }
                    };
                    return Err(PtcError::Protocol(format!(
                        "program exited without a done line ({}) with stderr: {}",
                        describe_status(status),
                        stderr_text(&stderr)
                    )));
                }
                Ok(Err(err)) => {
                    let _ = child.kill().await;
                    return Err(PtcError::Io(format!("read program stdout: {err}")));
                }
                Err(_) => {
                    let _ = child.kill().await;
                    return Err(PtcError::Timeout(self.timeout.as_millis() as u64));
                }
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let message: Value = match serde_json::from_str(trimmed) {
                Ok(message) => message,
                Err(err) => {
                    let _ = child.kill().await;
                    return Err(PtcError::Protocol(format!(
                        "stdout is not a JSON line ({trimmed:?}): {err}"
                    )));
                }
            };
            if message.get("call").and_then(Value::as_str) == Some("tool") {
                let id = message
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let name = message
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let arguments = message.get("arguments").cloned().unwrap_or(Value::Null);
                tool_calls += 1;
                match bridge.call_tool(name, arguments).await {
                    Ok(reply) => {
                        let response = json!({
                            "id": id,
                            "ok": !reply.is_error,
                            "content": reply.content
                        });
                        write_line(&mut stdin, &response).await?;
                    }
                    Err(PtcError::Cancelled) => {
                        let _ = child.kill().await;
                        return Err(PtcError::Cancelled);
                    }
                    // 白名单/工具失败回灌给程序，让它自己决定重试还是收尾。
                    Err(err) => {
                        let response = json!({
                            "id": id,
                            "ok": false,
                            "content": err.to_string()
                        });
                        write_line(&mut stdin, &response).await?;
                    }
                }
                continue;
            }
            if message.get("done").and_then(Value::as_bool) == Some(true) {
                let output = message
                    .get("output")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let error = message
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                // 程序已经结束；harness 会自己 exit，关掉 stdin 后等它真正退出。
                let _ = stdin.shutdown().await;
                match timeout(EXIT_GRACE, child.wait()).await {
                    Ok(_) => {}
                    Err(_) => {
                        let _ = child.kill().await;
                    }
                }
                return Ok(CodeResult {
                    output,
                    error,
                    tool_calls,
                });
            }
            // stdout 是独占控制通道：杂散输出直接报协议错，别让它被静默忽略。
            let _ = child.kill().await;
            return Err(PtcError::Protocol(format!(
                "unexpected stdout line: {trimmed:?}"
            )));
        }
    }
}

// 把一条回复写成一行 JSON 并 flush；失败说明子进程已经死了。
async fn write_line(stdin: &mut ChildStdin, message: &Value) -> Result<()> {
    let mut encoded = serde_json::to_string(message)
        .map_err(|err| PtcError::Protocol(format!("encode tool reply: {err}")))?;
    encoded.push('\n');
    stdin
        .write_all(encoded.as_bytes())
        .await
        .map_err(|err| PtcError::Io(format!("write tool reply to node: {err}")))?;
    stdin
        .flush()
        .await
        .map_err(|err| PtcError::Io(format!("flush tool reply to node: {err}")))
}

// 后台读走子进程 stderr，只保留末尾 4 KiB；返回共享环形缓冲。
fn capture_stderr(stderr: Option<ChildStderr>) -> Arc<StdMutex<StderrTail>> {
    let tail = Arc::new(StdMutex::new(StderrTail::default()));
    if let Some(mut stderr) = stderr {
        let sink = Arc::clone(&tail);
        tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            loop {
                match stderr.read(&mut chunk).await {
                    // 管道关闭（进程退出或被 kill）后任务自然结束。
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        if let Ok(mut tail) = sink.lock() {
                            tail.push(&chunk[..read]);
                        }
                    }
                }
            }
        });
    }
    tail
}

// 取 stderr 尾部的文本；锁被毒化时退回空串（只用于诊断，不值得再失败一次）。
fn stderr_text(tail: &Arc<StdMutex<StderrTail>>) -> String {
    tail.lock().map(|tail| tail.text()).unwrap_or_default()
}

// 把退出状态描述成错误文本；None 表示子进程没在宽限内退出、已被杀掉。
fn describe_status(status: Option<ExitStatus>) -> String {
    match status {
        Some(status) => match status.code() {
            Some(code) => format!("exit code {code}"),
            None => "terminated by a signal".to_string(),
        },
        None => "did not exit in time".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::Duration;

    use drust_agent::{ToolExecutor, ToolRun};
    use drust_tools::ToolContext;
    use serde_json::json;

    use super::{discover_node, NodeRunner};
    use crate::fixtures::{echo_registry, tool_call};
    use crate::{PtcExecutor, RUN_CODE};

    fn executor_for(runner: NodeRunner) -> PtcExecutor {
        PtcExecutor::new(Arc::new(runner), echo_registry(), Duration::from_secs(30))
            .allow_tool("echo")
    }

    async fn run_program(executor: &PtcExecutor, code: &str) -> ToolRun {
        let ctx = ToolContext::new(std::env::temp_dir());
        let cancel = Arc::new(AtomicBool::new(false));
        let runs = executor
            .execute(
                &[tool_call(RUN_CODE, json!({ "code": code }))],
                &ctx,
                &cancel,
            )
            .await;
        runs.into_iter()
            .next()
            .flatten()
            .expect("node run_code should produce a result")
    }

    // 没有 node 时 run 返回稳定的 node_unavailable 错误码。
    #[tokio::test]
    async fn a_missing_node_reports_node_unavailable() {
        let executor = executor_for(NodeRunner::without_node());
        let run = run_program(&executor, "return 1;").await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("node_unavailable"));
    }

    // 显式指向不存在的 node 路径：子进程起不来，报 io 错误而不是静默成功。
    #[tokio::test]
    async fn an_unusable_node_path_is_an_explicit_io_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let executor = executor_for(NodeRunner::with_node(dir.path().join("no-such-node")));
        let run = run_program(&executor, "return 1;").await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("io"));
        assert!(
            run.outcome.content.contains("spawn node"),
            "{}",
            run.outcome.content
        );
    }

    // 真进程冒烟：默认测试集跳过，用 --ignored 显式运行；本机没有 node 时自跳过。
    #[tokio::test]
    #[ignore = "needs a local node executable; skips itself when node is absent"]
    async fn node_runner_round_trips_a_tool_call() {
        if discover_node().is_none() {
            eprintln!("skipping: node not found on this machine");
            return;
        }
        let executor = executor_for(NodeRunner::new());
        // 正常路径：程序调工具 → Registry 里的 echo → 结果回灌 → 程序输出。
        let run = run_program(
            &executor,
            r#"const echoed = await tools.call("echo", { text: "hi" }); return "program says " + echoed;"#,
        )
        .await;
        assert!(
            !run.outcome.is_error,
            "unexpected error: {}",
            run.outcome.content
        );
        assert_eq!(run.outcome.content, "program says hi");

        // 程序自己抛错：结束行带 error，应映射成 program_error 而不是 runner 失败。
        let run = run_program(&executor, r#"throw new Error("boom");"#).await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("program_error"));
        assert!(run.outcome.content.contains("boom"));

        // 子进程超时：runner 的时限先到，杀掉 node 并映射成 timeout。
        let impatient = executor_for(NodeRunner::new().with_timeout(Duration::from_millis(100)));
        let run = run_program(&impatient, "await new Promise(() => {});").await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("timeout"));
    }
}
