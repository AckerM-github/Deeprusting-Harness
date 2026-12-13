//! 把 JSON-RPC 消息送进 MCP server 的传输层。
//!
//! 目前只有 stdio 一种实现：server 是子进程，stdin 读一行一个 JSON 对象，stdout 写
//! 一行一个 JSON 对象。本模块负责分帧、id 匹配与超时，不解析 MCP 语义；stderr
//! 由后台任务抽取最近的字节供失败报告使用。关键不变量：同一传输层的往返被
//! `Session` 的异步锁串行化，因此请求 id 与响应顺序一一对应。

use std::collections::VecDeque;
use std::process::Stdio;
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
}

/// stdio 传输层：通过管道与一个子进程对话。
pub struct StdioTransport {
    session: Mutex<Session>,
    stderr: Arc<StdMutex<StderrTail>>,
    timeout: Duration,
    child: Child,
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
    /// 传输层 drop 时子进程会被杀掉。必须在 Tokio 运行时内调用，
    /// 否则 stderr 抽取任务无处运行。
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
        Ok(Self {
            session: Mutex::new(Session {
                stdin,
                stdout: BufReader::new(stdout),
            }),
            stderr: stderr_tail,
            timeout: DEFAULT_TIMEOUT,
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
        let _ = self.child.start_kill();
    }
}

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
