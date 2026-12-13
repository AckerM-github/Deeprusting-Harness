//! Transports that carry JSON-RPC messages to an MCP server.
//!
//! The only transport shipped today is stdio: the server is a child process
//! that reads one JSON object per line on stdin and writes one per line on
//! stdout.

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

/// Default time to wait for a server response.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// How many bytes of each server's stderr are kept for failure reports.
pub(crate) const STDERR_TAIL_LIMIT: usize = 8 * 1024;

/// A ring buffer that keeps the most recent stderr bytes of one child process.
#[derive(Debug, Default)]
pub(crate) struct StderrTail {
    bytes: VecDeque<u8>,
}

impl StderrTail {
    /// Append `chunk`, dropping the oldest bytes beyond [`STDERR_TAIL_LIMIT`].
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

    /// Decode the buffered bytes lossily as UTF-8.
    pub(crate) fn text(&self) -> String {
        let (front, back) = self.bytes.as_slices();
        let mut bytes = Vec::with_capacity(self.bytes.len());
        bytes.extend_from_slice(front);
        bytes.extend_from_slice(back);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// A bidirectional channel that can carry JSON-RPC traffic to one server.
#[async_trait]
pub trait McpTransport: Send + Sync {
    /// Send one complete JSON-RPC request and return the response whose id
    /// matches the request id. Notifications read along the way are dropped.
    async fn roundtrip(&self, request: Value) -> Result<Value, McpError>;

    /// Send one JSON-RPC notification, which expects no response.
    async fn send(&self, notification: Value) -> Result<(), McpError>;

    /// The most recent stderr output captured from the server process.
    ///
    /// Transports that do not capture stderr, such as in-memory test
    /// transports, return an empty string.
    fn stderr_tail(&self) -> String {
        String::new()
    }
}

/// The stdio transport: a child process spoken to through pipes.
pub struct StdioTransport {
    session: Mutex<Session>,
    stderr: Arc<StdMutex<StderrTail>>,
    timeout: Duration,
    child: Child,
}

/// The pipes of a running server process, serialized as one unit.
struct Session {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl StdioTransport {
    /// Launch `config.command` and open a transport to it.
    ///
    /// The child's stderr is piped and drained by a background task into a
    /// bounded [`StderrTail`] ring buffer, and the child is killed when the
    /// transport is dropped. Must be called from within a Tokio runtime, so the
    /// stderr drain task has somewhere to run.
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

    /// Override how long one roundtrip may take.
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

/// Write one message as a single line.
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

/// Write one request and read until its response arrives.
async fn exchange(session: &mut Session, request: &Value, id: u64) -> Result<Value, McpError> {
    write_line(session, request).await?;
    read_response_for(&mut session.stdout, id).await
}

/// Read lines until the response with `id` shows up.
///
/// Notifications and responses for other ids are skipped. A closed stream is
/// [`McpError::Closed`] and a line that is not JSON is [`McpError::Json`].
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
