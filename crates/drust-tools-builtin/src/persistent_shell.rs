//! 持久 shell 工具：一个在调用之间保持状态的解释器。
//!
//! [Shell](crate::Shell) 每条命令都新起进程，变量与当前目录随调用一起消失。
//! 本工具改为按“工作目录键”保留单个长寿命解释器：每次调用把命令加一行哨兵
//! 写入会话 stdin，再一直读到哨兵返回，从而同时拿到该次调用的输出与退出码。
//!
//! 会话是进程级全局的（见 [sessions]），且表锁从不跨 await 持有：
//! 调用先取出会话、驱动它、再放回表里。会话在调用中途死亡（命令 `exit`、
//! shell 崩溃、管道断裂）时会被丢弃并记入 [restart_marks]，下次调用新建会话，
//! 并在回执开头写 `session restarted`。

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// 调用方未传 `timeout_ms` 时使用的超时（2 分钟）。
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// 调用方可以请求的最长超时（10 分钟）。
const MAX_TIMEOUT_MS: u64 = 600_000;
/// 单次调用合并输出保留的最大字符数。
const OUTPUT_LIMIT: usize = 16_000;
/// 截断时保留的头部字符数。
const OUTPUT_HEAD: usize = 12_000;
/// 截断时保留的尾部字符数。
const OUTPUT_TAIL: usize = 4_000;
/// 每条流最多捕获的字节数（256 KiB），用于限制内存占用。
const MAX_CAPTURE_BYTES: usize = 256 * 1024;
/// 等待中的调用轮询取消标志的间隔（25ms）。
const CANCEL_POLL: Duration = Duration::from_millis(25);
/// 拼接脚本与结果文本时使用的行分隔符。
const NEWLINE: &str = "\n";
/// [NEWLINE] 的字节形式，供按行读取使用。
const NEWLINE_BYTE: u8 = b'\n';

/// 让 PowerShell 常驻并从 stdin 读命令的参数。
const WINDOWS_SHELL_ARGS: &[&str] = &["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "-"];
/// Unix 上非交互 bash 的参数：不读 profile/rc，行为可预期。
const UNIX_SHELL_ARGS: &[&str] = &["--noprofile", "--norc"];

/// 在调用之间保持存活的 shell 中执行命令的工具。
///
/// 非零退出码以工具错误返回但保留会话；会话死亡则在下次调用自动重启并提示。
pub struct PersistentShell;

#[async_trait]
impl Tool for PersistentShell {
    fn name(&self) -> &str {
        "shell_persistent"
    }

    fn description(&self) -> &str {
        "Run a command in a shell that stays alive between calls, so variables and the working directory persist. A non-zero exit code is reported as an error but keeps the session; a session that died is restarted on the next call. Commands must not read from stdin. Windows uses PowerShell, Unix uses bash."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Command to run in the persistent shell."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TIMEOUT_MS,
                    "description": "Kill and reset the session after this many milliseconds."
                }
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }

    fn parallel_safe(&self) -> bool {
        // 同一目录只有一个会话，并发调用会互相抢 stdin/stdout。
        false
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        // 任意命令执行都必须经过用户审批。
        true
    }

    async fn call(&self, args: Value, context: &ToolContext) -> Result<ToolOutcome> {
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("command must be a string".to_string()))?;
        if command.trim().is_empty() {
            return Err(ToolError::InvalidArgs(
                "command must not be empty".to_string(),
            ));
        }
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_TIMEOUT_MS, |value| value.clamp(1, MAX_TIMEOUT_MS));

        if context.sandbox().is_some() {
            // 常驻进程无法按命令走沙箱启动，宁可直接拒绝并提示改用一次性 shell。
            return Err(ToolError::Denied(
                "shell_persistent cannot run under an OS sandbox; use shell instead".to_string(),
            ));
        }
        if context.is_cancelled() {
            // 已取消的 turn 不再执行命令，顺手清掉该目录的会话进程。
            if let Some(mut session) = take_session(&session_key(context.cwd())) {
                kill_session(&mut session).await;
            }
            return Err(ToolError::Cancelled);
        }

        let key = session_key(context.cwd());
        let mut restarted = take_restart_mark(&key);
        // 取会话前先用 try_wait 确认子进程还活着：只有 Ok(None) 表示仍在运行；
        // 已退出或状态取不到都视为旧会话已死，换新会话并标记重启。
        let mut session = match take_session(&key) {
            Some(mut existing) => match existing.child.try_wait() {
                Ok(None) => existing,
                _ => {
                    restarted = true;
                    spawn_session(context.cwd())?
                }
            },
            None => spawn_session(context.cwd())?,
        };

        let capture = Arc::new(Mutex::new(Capture::new()));
        let step = run_step(
            &mut session,
            command,
            timeout_ms,
            context,
            Arc::clone(&capture),
        )
        .await;

        // 四种结局各自决定会话去留：Done 放回表里复用，其余都要丢弃。
        match step {
            Step::Done { code } => {
                // stderr 由独立任务泵入，先等一下，让哨兵到达前写出的字节排空。
                tokio::time::sleep(Duration::from_millis(10)).await;
                let (body, body_seen) = take_capture(&capture);
                let (err_text, err_seen) = take_stderr(&session);
                // 会话健康，放回表里供下次调用复用。
                put_session(key, session);
                let combined = format!("{body}{err_text}");
                let output = truncate_output(&combined, body_seen + err_seen);
                let mut text = String::new();
                if restarted {
                    push_line(&mut text, "session restarted");
                }
                push_line(&mut text, &format!("exit code: {code}"));
                if !output.trim().is_empty() {
                    text.push_str(output.trim_end());
                }
                Ok(if code == 0 {
                    ToolOutcome::ok(text)
                } else {
                    ToolOutcome::error(text)
                })
            }
            Step::TimedOut => {
                let (body, body_seen) = take_capture(&capture);
                let (err_text, err_seen) = take_stderr(&session);
                kill_session(&mut session).await;
                let combined = format!("{body}{err_text}");
                let output = truncate_output(&combined, body_seen + err_seen);
                let mut text = String::new();
                if restarted {
                    push_line(&mut text, "session restarted");
                }
                push_line(
                    &mut text,
                    &format!("timed out after {timeout_ms} ms; session reset after timeout"),
                );
                if !output.trim().is_empty() {
                    text.push_str(output.trim_end());
                }
                Ok(ToolOutcome::error(text))
            }
            Step::Cancelled => {
                kill_session(&mut session).await;
                Err(ToolError::Cancelled)
            }
            Step::Lost(reason) => {
                let (body, body_seen) = take_capture(&capture);
                let (err_text, err_seen) = take_stderr(&session);
                drop(session);
                // 记下该目录需要重启：下次调用会在回执里提示 session restarted。
                mark_restart(&key);
                let combined = format!("{body}{err_text}");
                let output = truncate_output(&combined, body_seen + err_seen);
                let mut text = String::new();
                if restarted {
                    push_line(&mut text, "session restarted");
                }
                push_line(
                    &mut text,
                    &format!("session lost: {reason}; the next call will start a fresh session"),
                );
                if !output.trim().is_empty() {
                    text.push_str(output.trim_end());
                }
                Ok(ToolOutcome::error(text))
            }
        }
    }
}

/// 一个存活的 shell 进程，通过 stdio 管道按行驱动。
struct ShellSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: Arc<Mutex<Capture>>,
}

/// 有界文本缓冲区：由 stdout 泵或 stderr 读取任务喂入。
///
/// `seen` 记录累计写入的字符数（即使文本已被头部裁剪），用于报告省略了多少。
struct Capture {
    text: String,
    seen: usize,
}

impl Capture {
    fn new() -> Self {
        Self {
            text: String::new(),
            seen: 0,
        }
    }

    /// 追加一块数据；超过上限后丢弃最旧的字节，保证缓冲区不超 MAX_CAPTURE_BYTES。
    fn push(&mut self, chunk: &[u8]) {
        let text = String::from_utf8_lossy(chunk);
        self.seen += text.chars().count();
        self.text.push_str(&text);
        if self.text.len() > MAX_CAPTURE_BYTES {
            let mut cut = self.text.len() - MAX_CAPTURE_BYTES;
            while cut < self.text.len() && !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
        }
    }

    /// 取走已捕获的文本，同时返回其累计字符数。
    fn take(&mut self) -> (String, usize) {
        let seen = self.seen;
        self.seen = 0;
        (std::mem::take(&mut self.text), seen)
    }
}

/// 一次命令往返的结局。
enum Step {
    /// 哨兵返回，附带该次命令的退出码。
    Done { code: i32 },
    /// 超过 deadline，会话已被杀掉。
    TimedOut,
    /// turn 被取消，会话已被杀掉。
    Cancelled,
    /// 管道断裂，或进程在哨兵返回之前就退出了。
    Lost(String),
}

/// 所有存活会话，按规范化后的工作目录索引。
fn sessions() -> &'static Mutex<HashMap<String, ShellSession>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, ShellSession>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 记录哪些目录的会话死过；这些目录的下次调用必须提示重启。
fn restart_marks() -> &'static Mutex<HashSet<String>> {
    static MARKS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    MARKS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 锁住会话表；忽略无关 panic 造成的锁中毒（会话数据本身仍可用）。
fn table() -> MutexGuard<'static, HashMap<String, ShellSession>> {
    sessions()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 锁住一个 capture，同样忽略锁中毒。
fn lock_capture(capture: &Mutex<Capture>) -> MutexGuard<'_, Capture> {
    capture
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 若存在，把 `key` 对应的会话从表里取走（取出后再驱动，锁不跨 await）。
fn take_session(key: &str) -> Option<ShellSession> {
    table().remove(key)
}

/// 把健康的会话放回表里。
fn put_session(key: String, session: ShellSession) {
    table().insert(key, session);
}

/// 记住 `key` 丢过会话，使下次调用提示重启。
fn mark_restart(key: &str) {
    restart_marks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key.to_string());
}

/// 取出并清除 `key` 的重启标记。
fn take_restart_mark(key: &str) -> bool {
    restart_marks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(key)
}

/// 向 `text` 追加一行并补换行。
fn push_line(text: &mut String, line: &str) {
    text.push_str(line);
    text.push_str(NEWLINE);
}

/// `cwd` 的规范化形式，用作会话键。
///
/// canonicalize 失败（目录不存在等）时退回原路径，保证键总能算出来。
fn session_key(cwd: &Path) -> String {
    std::fs::canonicalize(cwd)
        .unwrap_or_else(|_| cwd.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// 把一块数据追加到 `capture` 背后的缓冲区。
fn push_capture(capture: &Mutex<Capture>, chunk: &[u8]) {
    lock_capture(capture).push(chunk);
}

// 取走 capture 中的文本与累计字符数；锁在本函数内即释放。
fn take_capture(capture: &Mutex<Capture>) -> (String, usize) {
    lock_capture(capture).take()
}

// stderr 与 stdout 共用同一个 Capture 结构，这里只是转调。
fn take_stderr(session: &ShellSession) -> (String, usize) {
    take_capture(&session.stderr)
}

/// 杀掉会话并最多等 2 秒让进程真正消失，避免僵尸进程与句柄泄漏。
async fn kill_session(session: &mut ShellSession) {
    let _ = session.child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), session.child.wait()).await;
}

/// 生成唯一的纯十六进制哨兵，使输出能与命令文本区分开。
///
/// 由进程 id、纳秒时间与自增计数拼成；纯 hex 避免被 shell 特殊字符解释。
fn new_sentinel() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!("{:x}{:x}{:x}", std::process::id(), nanos, count)
}

/// 构造脚本：先执行 `command`，再回显带退出状态的哨兵行。
///
/// Windows 上每次先清零 `$LASTEXITCODE`，因为 PowerShell 里非原生命令不会更新它；
/// Unix 上用 `$?` 取上一条命令的退出码。
fn sentinel_script(command: &str, sentinel: &str) -> String {
    let sentinel_line = if cfg!(windows) {
        format!("Write-Output \"__DRUST_{sentinel}__$LASTEXITCODE\"")
    } else {
        format!("echo \"__DRUST_{sentinel}__$?\"")
    };
    let mut script = if cfg!(windows) {
        "$global:LASTEXITCODE = 0".to_string()
    } else {
        String::new()
    };
    script.push_str(NEWLINE);
    script.push_str(command);
    script.push_str(NEWLINE);
    script.push_str(&sentinel_line);
    script.push_str(NEWLINE);
    script
}

/// 在 `haystack` 中查找 `needle`，返回其字节偏移。
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// 按行读取直到出现哨兵，然后返回哨兵之后文本里的退出码。
///
/// 哨兵可能出现在行中间（命令输出没换行），因此要先把哨兵前的部分记入 capture，
/// 再解析哨兵之后的剩余文本。
async fn pump_until_sentinel(
    reader: &mut BufReader<ChildStdout>,
    marker: &str,
    capture: &Mutex<Capture>,
) -> std::io::Result<Option<String>> {
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let read = reader.read_until(NEWLINE_BYTE, &mut buffer).await?;
        if read == 0 {
            return Ok(None);
        }
        if let Some(position) = find_subslice(&buffer, marker.as_bytes()) {
            if position > 0 {
                push_capture(capture, &buffer[..position]);
            }
            let code = String::from_utf8_lossy(&buffer[position + marker.len()..]);
            return Ok(Some(code.trim().to_string()));
        }
        push_capture(capture, &buffer);
    }
}

/// 把会话的 stderr 持续读入共享 capture，直到管道关闭。
///
/// stderr 用独立任务泵入，主流程才能只等哨兵而不被 stderr 阻塞。
fn spawn_stderr_reader(stderr: ChildStderr, capture: Arc<Mutex<Capture>>) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(NEWLINE_BYTE, &mut buffer).await {
                Ok(0) => break,
                Ok(_) => push_capture(&capture, &buffer),
                Err(_) => break,
            }
        }
    });
}

/// 在 `cwd` 下启动一个新的 shell 会话；候选程序按顺序尝试，全部缺失才报错。
fn spawn_session(cwd: &Path) -> Result<ShellSession> {
    let candidates: &[(&str, &[&str])] = if cfg!(windows) {
        &[
            ("pwsh", WINDOWS_SHELL_ARGS),
            ("powershell.exe", WINDOWS_SHELL_ARGS),
        ]
    } else {
        &[("bash", UNIX_SHELL_ARGS)]
    };
    let mut last_error = None;
    for (program, args) in candidates {
        let mut command = Command::new(program);
        command
            .args(*args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match command.spawn() {
            Ok(mut child) => {
                let stdin = child
                    .stdin
                    .take()
                    .ok_or_else(|| ToolError::Io("persistent shell has no stdin".to_string()))?;
                let stdout = child
                    .stdout
                    .take()
                    .ok_or_else(|| ToolError::Io("persistent shell has no stdout".to_string()))?;
                let stderr = child
                    .stderr
                    .take()
                    .ok_or_else(|| ToolError::Io("persistent shell has no stderr".to_string()))?;
                let capture = Arc::new(Mutex::new(Capture::new()));
                spawn_stderr_reader(stderr, Arc::clone(&capture));
                return Ok(ShellSession {
                    child,
                    stdin,
                    stdout: BufReader::new(stdout),
                    stderr: capture,
                });
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                last_error = Some(error);
            }
            Err(error) => {
                return Err(ToolError::Io(format!("failed to start {program}: {error}")));
            }
        }
    }
    let reason = last_error.map_or_else(
        || "no candidate program".to_string(),
        |error| error.to_string(),
    );
    Err(ToolError::Io(format!(
        "no persistent shell program was found: {reason}"
    )))
}

/// 跑一次命令往返：写入脚本，然后等哨兵（或超时、取消）。
async fn run_step(
    session: &mut ShellSession,
    command: &str,
    timeout_ms: u64,
    context: &ToolContext,
    capture: Arc<Mutex<Capture>>,
) -> Step {
    let sentinel = new_sentinel();
    let marker = format!("__DRUST_{sentinel}__");
    let script = sentinel_script(command, &sentinel);
    if let Err(error) = session.stdin.write_all(script.as_bytes()).await {
        return Step::Lost(format!("could not write to the shell: {error}"));
    }
    if let Err(error) = session.stdin.flush().await {
        return Step::Lost(format!("could not flush the shell input: {error}"));
    }

    let step = {
        // 三个 future 一起 select：读到哨兵、到达 deadline、turn 被取消，先到先赢。
        // 用 pin! 是为了在 select 里反复轮询同一组 future。
        let read = pump_until_sentinel(&mut session.stdout, &marker, &capture);
        tokio::pin!(read);
        let deadline = tokio::time::sleep(Duration::from_millis(timeout_ms));
        tokio::pin!(deadline);
        let cancel = wait_for_cancel(context);
        tokio::pin!(cancel);
        tokio::select! {
            result = &mut read => match result {
                Ok(Some(code)) => Step::Done { code: parse_exit_code(&code) },
                Ok(None) => Step::Lost("the shell exited before the command finished".to_string()),
                Err(error) => Step::Lost(format!("could not read from the shell: {error}")),
            },
            _ = &mut deadline => Step::TimedOut,
            _ = &mut cancel => Step::Cancelled,
        }
    };
    step
}

/// 等 turn 被取消后才返回；轮询而非订阅，避免把取消信号暴露给工具层。
async fn wait_for_cancel(context: &ToolContext) {
    while !context.is_cancelled() {
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

/// 把哨兵标记之后的文本解析成退出码；解析失败按 0 处理（shell 没给出状态）。
fn parse_exit_code(text: &str) -> i32 {
    text.trim().parse::<i32>().unwrap_or(0)
}

/// 把合并输出裁剪到 [OUTPUT_LIMIT] 字符，并保留首尾两端。
///
/// 按字符而不是字节计算：见到的总量用 `seen`（含已被裁剪掉的部分），
/// 因此省略量可以准确报出来。
fn truncate_output(text: &str, seen: usize) -> String {
    if seen <= OUTPUT_LIMIT {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= OUTPUT_HEAD + OUTPUT_TAIL {
        return format!(
            "[... {} characters omitted ...]\n{text}",
            seen.saturating_sub(chars.len())
        );
    }
    let head: String = chars[..OUTPUT_HEAD].iter().collect();
    let tail: String = chars[chars.len() - OUTPUT_TAIL..].iter().collect();
    format!(
        "{head}\n\n[... {} characters omitted ...]\n\n{tail}",
        seen.saturating_sub(OUTPUT_HEAD + OUTPUT_TAIL)
    )
}

/// 按 key 杀掉会话但不做异步等待；只用于测试清理。
#[cfg(test)]
fn kill_session_now(key: &str) {
    if let Some(mut session) = take_session(key) {
        let _ = session.child.start_kill();
    }
}

/// `key` 是否还有存活会话；只用于测试断言。
#[cfg(test)]
fn has_session(key: &str) -> bool {
    table().contains_key(key)
}

// 测试覆盖元数据约定、截断策略、变量/目录持久、退出码、超时/取消/失去会话与 stderr 合并。
#[cfg(test)]
mod tests {
    use super::*;

    /// 测试结束后（即使测试失败）杀掉遗留会话，避免进程泄漏到后续测试。
    struct SessionCleanup(String);

    impl Drop for SessionCleanup {
        fn drop(&mut self) {
            kill_session_now(&self.0);
        }
    }

    // 统一造临时目录 + 上下文，并注册清理守卫。
    fn setup() -> (tempfile::TempDir, drust_tools::ToolContext, SessionCleanup) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let context = drust_tools::ToolContext::new(directory.path());
        let cleanup = SessionCleanup(session_key(directory.path()));
        (directory, context, cleanup)
    }

    // 按平台选命令：PowerShell 与 bash 各给一份。
    fn shell_command(powershell: &str, bash: &str) -> String {
        if cfg!(windows) {
            powershell.to_string()
        } else {
            bash.to_string()
        }
    }

    // 跨平台的 echo 命令。
    fn echo(text: &str) -> String {
        if cfg!(windows) {
            format!("Write-Output '{text}'")
        } else {
            format!("echo '{text}'")
        }
    }

    // 以默认参数执行一次持久 shell 调用，期望返回 ToolOutcome（而非 Err）。
    async fn run(
        tool: &PersistentShell,
        context: &drust_tools::ToolContext,
        command: String,
    ) -> drust_tools::ToolOutcome {
        tool.call(serde_json::json!({ "command": command }), context)
            .await
            .expect("persistent shell call")
    }

    // 工具名、并发安全、审批与 schema 的封闭性都要符合约定。
    #[test]
    fn metadata_follows_the_shell_conventions() {
        let tool = PersistentShell;
        assert_eq!(tool.name(), "shell_persistent");
        assert!(!tool.parallel_safe());
        assert!(tool.requires_approval(&serde_json::json!({})));
        let schema = tool.schema();
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
        assert_eq!(schema["required"], serde_json::json!(["command"]));
        assert_eq!(
            schema["properties"]["command"]["minLength"],
            serde_json::json!(1)
        );
    }

    // 截断保留头尾，并报告省略的字符数；未超限时原样返回。
    #[test]
    fn truncation_keeps_the_head_and_the_tail() {
        let text = format!("{}z", "x".repeat(20_000));
        let truncated = truncate_output(&text, 20_001);
        assert!(truncated.contains("characters omitted"), "{truncated}");
        assert!(truncated.starts_with('x'));
        assert!(truncated.ends_with('z'));
        // 头部保留 OUTPUT_HEAD 个字符，尾部保留其余的配额。
        assert_eq!(
            truncated.chars().filter(|value| *value == 'x').count(),
            OUTPUT_LIMIT - 1
        );
        assert_eq!(truncate_output("short", 5), "short");
    }

    // 缺 command 或纯空白都算参数错误。
    #[tokio::test]
    async fn empty_command_is_rejected() {
        let (_directory, context, _cleanup) = setup();
        let tool = PersistentShell;
        let missing = tool.call(serde_json::json!({}), &context).await;
        assert!(matches!(
            missing,
            Err(drust_tools::ToolError::InvalidArgs(_))
        ));
        let blank = tool
            .call(serde_json::json!({ "command": "   " }), &context)
            .await;
        assert!(matches!(blank, Err(drust_tools::ToolError::InvalidArgs(_))));
    }

    // 变量跨调用存活：第一次赋值，第二次仍能读到。
    #[tokio::test]
    async fn variables_survive_between_calls() {
        let (_directory, context, _cleanup) = setup();
        let tool = PersistentShell;
        let set = run(
            &tool,
            &context,
            shell_command("$drust_persisted = 41", "drust_persisted=41"),
        )
        .await;
        assert!(!set.is_error, "{}", set.content);
        let read = run(
            &tool,
            &context,
            shell_command("$drust_persisted + 1", "echo $((drust_persisted + 1))"),
        )
        .await;
        assert!(!read.is_error, "{}", read.content);
        assert!(read.content.contains("42"), "{}", read.content);
    }

    // 工作目录跨调用存活：cd 之后 pwd 仍在子目录。
    #[tokio::test]
    async fn working_directory_survives_between_calls() {
        let (directory, context, _cleanup) = setup();
        let inner = directory.path().join("inner");
        std::fs::create_dir_all(&inner).expect("inner directory");
        let tool = PersistentShell;
        let moved = run(
            &tool,
            &context,
            shell_command("Set-Location 'inner'", "cd inner"),
        )
        .await;
        assert!(!moved.is_error, "{}", moved.content);
        let located = run(&tool, &context, shell_command("(Get-Location).Path", "pwd")).await;
        assert!(!located.is_error, "{}", located.content);
        assert!(located.content.contains("inner"), "{}", located.content);
    }

    // 非零退出码是工具错误但会话保留，下一次调用仍可复用且不提示重启。
    #[tokio::test]
    async fn nonzero_exit_code_is_an_error_but_keeps_the_session() {
        let (_directory, context, _cleanup) = setup();
        let key = session_key(context.cwd());
        let tool = PersistentShell;
        let failed = run(
            &tool,
            &context,
            shell_command("cmd /c exit 3", "sh -c 'exit 3'"),
        )
        .await;
        assert!(failed.is_error, "{}", failed.content);
        assert!(
            failed.content.contains("exit code: 3"),
            "{}",
            failed.content
        );
        assert!(has_session(&key));
        let alive = run(&tool, &context, echo("still-alive")).await;
        assert!(!alive.is_error, "{}", alive.content);
        assert!(alive.content.contains("still-alive"), "{}", alive.content);
        assert!(
            !alive.content.contains("session restarted"),
            "{}",
            alive.content
        );
    }

    // 超时会杀掉会话并提示 reset，下一次调用自动起新会话。
    #[tokio::test]
    async fn timeout_resets_the_session() {
        let (_directory, context, _cleanup) = setup();
        let key = session_key(context.cwd());
        let tool = PersistentShell;
        let timed_out = tool
            .call(
                serde_json::json!({
                    "command": shell_command("Start-Sleep -Seconds 5", "sleep 5"),
                    "timeout_ms": 300,
                }),
                &context,
            )
            .await
            .expect("persistent shell call");
        assert!(timed_out.is_error, "{}", timed_out.content);
        assert!(
            timed_out.content.contains("timed out"),
            "{}",
            timed_out.content
        );
        assert!(
            timed_out.content.contains("session reset after timeout"),
            "{}",
            timed_out.content
        );
        assert!(!has_session(&key));
        let revived = run(&tool, &context, echo("after-timeout")).await;
        assert!(!revived.is_error, "{}", revived.content);
    }

    // 长输出被截断成头尾两段，总量受 OUTPUT_LIMIT 约束。
    #[tokio::test]
    async fn long_output_is_truncated_keeping_both_ends() {
        let (_directory, context, _cleanup) = setup();
        let tool = PersistentShell;
        let output = run(
            &tool,
            &context,
            shell_command(
                "Write-Output ('x' * 20000)",
                "printf 'x%.0s' $(seq 1 20000)",
            ),
        )
        .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(
            output.content.contains("characters omitted"),
            "{}",
            output.content
        );
        assert!(output.content.chars().count() <= OUTPUT_LIMIT + 200);
    }

    // turn 取消时返回 Cancelled，并杀掉该目录的会话。
    #[tokio::test]
    async fn cancellation_kills_the_session() {
        let (_directory, context, _cleanup) = setup();
        let key = session_key(context.cwd());
        let tool = PersistentShell;
        let first = run(&tool, &context, echo("before-cancel")).await;
        assert!(!first.is_error, "{}", first.content);
        context
            .cancel_flag()
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let cancelled = tool
            .call(
                serde_json::json!({ "command": echo("after-cancel") }),
                &context,
            )
            .await;
        assert!(matches!(cancelled, Err(drust_tools::ToolError::Cancelled)));
        assert!(!has_session(&key));
    }

    // 会话因 `exit` 死亡后，下次调用自动重启并在回执开头提示。
    #[tokio::test]
    async fn dead_session_is_restarted_on_the_next_call() {
        let (_directory, context, _cleanup) = setup();
        let tool = PersistentShell;
        let exited = run(&tool, &context, shell_command("exit", "exit")).await;
        assert!(exited.is_error, "{}", exited.content);
        let revived = run(&tool, &context, echo("revived")).await;
        assert!(!revived.is_error, "{}", revived.content);
        assert!(
            revived.content.starts_with("session restarted"),
            "{}",
            revived.content
        );
        assert!(revived.content.contains("revived"), "{}", revived.content);
    }

    // stderr 与 stdout 合并进同一份输出。
    #[tokio::test]
    async fn stderr_is_merged_into_the_output() {
        let (_directory, context, _cleanup) = setup();
        let tool = PersistentShell;
        let output = run(
            &tool,
            &context,
            shell_command(
                "[Console]::Error.WriteLine('drust-stderr-marker')",
                "echo drust-stderr-marker 1>&2",
            ),
        )
        .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(
            output.content.contains("drust-stderr-marker"),
            "{}",
            output.content
        );
    }
}
