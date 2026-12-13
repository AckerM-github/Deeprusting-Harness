//! 把 JSON-RPC 消息送进 MCP server 的传输层。
//!
//! 目前只有 stdio 一种实现：server 是子进程，stdin 读一行一个 JSON 对象，stdout 写
//! 一行一个 JSON 对象。本模块负责分帧、id 匹配与超时，不解析 MCP 语义；stderr
//! 由后台任务抽取最近的字节供失败报告使用。关键不变量：同一传输层的往返被
//! `Session` 的异步锁串行化，因此请求 id 与响应顺序一一对应。

use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::error::McpError;
use crate::McpServerConfig;

/// 等待 server 响应的默认时长。
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// 为失败报告保留的每个 server stderr 字节数上限。
pub(crate) const STDERR_TAIL_LIMIT: usize = 8 * 1024;

/// 环形缓冲，保存一个子进程最近的 stderr 字节。
#[derive(Debug, Default)]
pub(crate) struct StderrTail {
    bytes: VecDeque<u8>,
}

impl StderrTail {
    /// 追加 `chunk`，超出 [`STDERR_TAIL_LIMIT`] 的旧字节被丢弃。
    pub(crate) fn push(&mut self, chunk: &[u8]) {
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

    /// 把缓冲字节按 UTF-8 有损解码成字符串。
    pub(crate) fn text(&self) -> String {
        let (front, back) = self.bytes.as_slices();
        let mut bytes = Vec::with_capacity(self.bytes.len());
        bytes.extend_from_slice(front);
        bytes.extend_from_slice(back);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// 能把 JSON-RPC 流量送进单个 server 的双向通道。
#[async_trait]
pub trait McpTransport: Send + Sync {
    /// 发送一个完整 JSON-RPC 请求，返回 id 与之匹配的响应；途中读到的
    /// 通知与其他 id 的消息一律丢弃。
    ///
    /// # Errors
    ///
    /// 传输关闭返回 [`McpError::Closed`]，超时返回 [`McpError::Timeout`]，
    /// 不是合法 JSON 的行返回 [`McpError::Json`]。
    async fn roundtrip(&self, request: Value) -> Result<Value, McpError>;

    /// 发送一个不期待响应的 JSON-RPC 通知。
    ///
    /// # Errors
    ///
    /// 写入失败返回 [`McpError::Closed`]，超时返回 [`McpError::Timeout`]。
    async fn send(&self, notification: Value) -> Result<(), McpError>;

    /// 从 server 进程捕获的最近 stderr 输出。
    ///
    /// 不捕获 stderr 的实现（例如内存版测试传输层）返回空串。
    fn stderr_tail(&self) -> String {
        String::new()
    }

    /// server 进程是否仍然存活。
    ///
    /// 内存版测试传输层默认恒为 true；真实 stdio 传输层由后台监视任务在子进程
    /// 退出后置为 false，host 据此把 Ready 状态纠正为 Failed。
    fn is_alive(&self) -> bool {
        true
    }
}

/// stdio 传输层：通过管道与一个子进程对话。
pub struct StdioTransport {
    session: Mutex<Session>,
    stderr: Arc<StdMutex<StderrTail>>,
    timeout: Duration,
    /// 子进程句柄。用 std 锁包住，Drop 与存活探测都要在同步上下文里访问它。
    child: Arc<StdMutex<Child>>,
    /// 子进程存活位，由下面的监视任务在进程退出后置 false。
    alive: Arc<AtomicBool>,
    /// 子进程 pid；用于 Drop 时清理整棵进程树。
    pid: Option<u32>,
}

/// 运行中 server 进程的管道；作为一个整体被串行化使用。
struct Session {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl StdioTransport {
    /// 启动 `config.command` 并建立到它的传输层。
    ///
    /// 子进程的 stderr 被接管，由后台任务排进有界的 [`StderrTail`] 环形缓冲；
    /// 传输层 drop 时子进程（Windows 上连同其子进程树）会被杀掉。必须
    /// 在 Tokio 运行时内调用，否则 stderr 抽取任务与存活监视任务无处运行。
    ///
    /// # Errors
    ///
    /// 进程无法启动返回 [`McpError::Spawn`]；进程没有 stdin/stdout 管道返回
    /// [`McpError::Protocol`]。
    pub fn spawn(config: &McpServerConfig) -> Result<Self, McpError> {
        let mut command = Command::new(&config.command);
        command
            .args(&config.args)
            .envs(&config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| McpError::Spawn {
            command: config.command.clone(),
            message: error.to_string(),
        })?;
        // pid 在丢弃 child 之前取，供 Drop 里清理整棵进程树。
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Protocol("server process has no stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Protocol("server process has no stdout pipe".into()))?;
        let stderr = child.stderr.take();
        let stderr_tail = Arc::new(StdMutex::new(StderrTail::default()));
        if let Some(mut stderr) = stderr {
            let tail = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let mut chunk = [0u8; 4096];
                loop {
                    match stderr.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => {
                            if let Ok(mut tail) = tail.lock() {
                                tail.push(&chunk[..read]);
                            }
                        }
                    }
                }
            });
        }
        let child = Arc::new(StdMutex::new(child));
        let alive = Arc::new(AtomicBool::new(true));
        {
            // 监视任务在 Tokio 上下文里轮询子进程退出，把存活位翻成 false；
            // host 的同步 status() 只读这个原子位，因而不需要在无运行时的
            // 上下文里调用 tokio Child::try_wait。
            let child = Arc::clone(&child);
            let alive = Arc::clone(&alive);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let exited = match child.lock() {
                        Ok(mut child) => !matches!(child.try_wait(), Ok(None)),
                        // 锁中毒说明持有者 panic 了，按已退出处理，避免永远报 Ready。
                        Err(_) => true,
                    };
                    if exited {
                        alive.store(false, Ordering::SeqCst);
                        break;
                    }
                }
            });
        }
        Ok(Self {
            session: Mutex::new(Session {
                stdin,
                stdout: BufReader::new(stdout),
            }),
            stderr: stderr_tail,
            timeout: DEFAULT_TIMEOUT,
            alive,
            pid,
            child,
        })
    }

    /// 覆盖单次往返允许的时长。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        // 先清整棵进程树再杀直接子进程：Windows 上 server 常常再拉起子进程，
        // 只杀直接子进程会留下孤儿。
        if let Some(pid) = self.pid {
            kill_process_tree(pid);
        }
        if let Ok(mut child) = self.child.lock() {
            let _ = child.start_kill();
        }
    }
}

/// 尽力杀掉 pid 及其子进程树。
///
/// Windows 用系统自带的 taskkill /T：不引入新依赖（本 crate 没有 windows-sys），
/// 执行失败只会让系统在父进程退出后自行回收孤儿子进程。
#[cfg(windows)]
fn kill_process_tree(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// 非 Windows 平台的进程树清理。
///
/// 没有 libc / 进程组 API 就无法安全地枚举子进程，因此这里退化为空操作，
/// 由随后的 start_kill 杀掉直接子进程；孙进程留给系统回收。
#[cfg(not(windows))]
fn kill_process_tree(_pid: u32) {}

#[async_trait]
impl McpTransport for StdioTransport {
    async fn roundtrip(&self, request: Value) -> Result<Value, McpError> {
        let id = request
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| McpError::Protocol("request is missing a numeric id".into()))?;
        let mut session = self.session.lock().await;
        match timeout(self.timeout, exchange(&mut session, &request, id)).await {
            Ok(result) => result,
            Err(_) => Err(McpError::Timeout),
        }
    }

    async fn send(&self, notification: Value) -> Result<(), McpError> {
        let mut session = self.session.lock().await;
        match timeout(self.timeout, write_line(&mut session, &notification)).await {
            Ok(result) => result,
            Err(_) => Err(McpError::Timeout),
        }
    }

    fn stderr_tail(&self) -> String {
        self.stderr
            .lock()
            .map(|tail| tail.text())
            .unwrap_or_default()
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }
}

/// 把一条消息写成单独一行（JSON + 换行）并 flush。
async fn write_line(session: &mut Session, message: &Value) -> Result<(), McpError> {
    let mut line = serde_json::to_string(message)?;
    line.push('\n');
    session
        .stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|_| McpError::Closed)?;
    session.stdin.flush().await.map_err(|_| McpError::Closed)
}

/// 写一个请求，并一直读到它的响应到达。
async fn exchange(session: &mut Session, request: &Value, id: u64) -> Result<Value, McpError> {
    write_line(session, request).await?;
    read_response_for(&mut session.stdout, id).await
}

/// 持续读行，直到出现 `id` 对应的响应。
///
/// 通知与其他 id 的响应会被跳过。流关闭返回 [`McpError::Closed`]，
/// 不是 JSON 的行返回 [`McpError::Json`]。
pub(crate) async fn read_response_for<R>(reader: &mut R, id: u64) -> Result<Value, McpError>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .await
            .map_err(|_| McpError::Closed)?;
        if read == 0 {
            return Err(McpError::Closed);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let message: Value = serde_json::from_str(trimmed)?;
        match message.get("id").and_then(Value::as_u64) {
            Some(response_id) if response_id == id => return Ok(message),
            _ => continue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(command: &str, args: &[&str]) -> McpServerConfig {
        McpServerConfig {
            name: "test-server".into(),
            command: command.into(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            env: std::collections::BTreeMap::new(),
        }
    }

    /// tasklist 查询进程是否存在；查询失败时保守地认为还在。
    #[cfg(windows)]
    fn process_exists(pid: u32) -> bool {
        let filter = format!("PID eq {pid}");
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &filter, "/NH", "/FO", "CSV"])
            .output();
        match output {
            Ok(output) => String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\"")),
            Err(_) => true,
        }
    }

    /// 用 CIM 查某个父进程的子进程，供进程树清理测试断言孙进程也死了。
    #[cfg(windows)]
    fn child_pids(parent: u32) -> Vec<u32> {
        let script =
            format!("(Get-CimInstance Win32_Process -Filter 'ParentProcessId={parent}').ProcessId");
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output();
        match output {
            Ok(output) => String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.trim().parse::<u32>().ok())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 子进程退出后存活位要翻成 false，host 才能发现 MCP server 崩溃。
    #[cfg(windows)]
    #[tokio::test]
    async fn is_alive_turns_false_after_the_child_exits() {
        let transport = StdioTransport::spawn(&config("cmd", &["/C", "exit /b 0"])).expect("spawn");
        for _ in 0..50 {
            if !transport.is_alive() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("server process exit was not observed within 5s");
    }

    /// drop 传输层要清掉整个进程树，而不只是直接子进程。
    #[cfg(windows)]
    #[tokio::test]
    async fn drop_kills_the_whole_process_tree() {
        // cmd 常驻等待 ping 结束，ping 是它的子进程，借此验证 /T 的树清理。
        let transport = StdioTransport::spawn(&config("cmd", &["/C", "ping -n 60 127.0.0.1 >NUL"]))
            .expect("spawn");
        let parent = transport.pid.expect("child pid");
        assert!(process_exists(parent), "direct child should be running");

        let mut grandchildren = Vec::new();
        for _ in 0..30 {
            grandchildren = child_pids(parent);
            if !grandchildren.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            !grandchildren.is_empty(),
            "expected the test server to spawn a grandchild process"
        );

        drop(transport);

        for _ in 0..50 {
            if !process_exists(parent) && grandchildren.iter().all(|pid| !process_exists(*pid)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "process tree was not cleaned up: parent alive={} grandchildren={:?}",
            process_exists(parent),
            grandchildren
                .iter()
                .map(|pid| (*pid, process_exists(*pid)))
                .collect::<Vec<_>>()
        );
    }
}
