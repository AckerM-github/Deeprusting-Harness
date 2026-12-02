//! Transports that carry JSON-RPC messages to an MCP server.
//!
//! The only transport shipped today is stdio: the server is a child process
//! that reads one JSON object per line on stdin and writes one per line on
//! stdout.

use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::error::McpError;
use crate::McpServerConfig;

/// Default time to wait for a server response.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// A bidirectional channel that can carry JSON-RPC traffic to one server.
#[async_trait]
pub trait McpTransport: Send + Sync {
    /// Send one complete JSON-RPC request and return the response whose id
    /// matches the request id. Notifications read along the way are dropped.
    async fn roundtrip(&self, request: Value) -> Result<Value, McpError>;

    /// Send one JSON-RPC notification, which expects no response.
    async fn send(&self, notification: Value) -> Result<(), McpError>;
}

/// The stdio transport: a child process spoken to through pipes.
pub struct StdioTransport {
    session: Mutex<Session>,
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
    /// The child inherits stderr so server logs stay visible, and it is killed
    /// when the transport is dropped.
    pub fn spawn(config: &McpServerConfig) -> Result<Self, McpError> {
        let mut command = Command::new(&config.command);
        command
            .args(&config.args)
            .envs(&config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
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
        Ok(Self {
            session: Mutex::new(Session {
                stdin,
                stdout: BufReader::new(stdout),
            }),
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
