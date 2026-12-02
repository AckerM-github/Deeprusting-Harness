//! MCP failures.

use thiserror::Error;

/// Everything an MCP client can fail with.
#[derive(Debug, Error)]
pub enum McpError {
    /// The server process could not be launched.
    #[error("failed to spawn {command}: {message}")]
    Spawn {
        /// Command that failed to start.
        command: String,
        /// Operating-system error text.
        message: String,
    },
    /// A request did not receive a response in time.
    #[error("timed out waiting for the mcp server")]
    Timeout,
    /// The server process exited or closed its stdout.
    #[error("mcp server closed the transport")]
    Closed,
    /// A message on the wire was not valid JSON, or one could not be encoded.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// A message did not match the JSON-RPC or MCP contract.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The server answered with a JSON-RPC error object.
    #[error("rpc error {code}: {message}")]
    Rpc {
        /// JSON-RPC error code.
        code: i64,
        /// Human-readable error message.
        message: String,
    },
    /// The configuration could not be read or is invalid.
    #[error("config error: {0}")]
    Config(String),
}
