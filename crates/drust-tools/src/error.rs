//! Tool-side failures.

use thiserror::Error;

/// Why a tool call failed before it produced a result.
#[derive(Debug, Error)]
pub enum ToolError {
    /// The model sent arguments the tool cannot use.
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    /// The tool is not registered.
    #[error("unknown tool: {0}")]
    Unknown(String),
    /// Two tools claimed the same name.
    #[error("tool {0} is registered twice")]
    Duplicate(String),
    /// A path or resource is missing.
    #[error("not found: {0}")]
    NotFound(String),
    /// Filesystem or process failure.
    #[error("io failure: {0}")]
    Io(String),
    /// Policy refused the call.
    #[error("denied: {0}")]
    Denied(String),
    /// The call took too long.
    #[error("timed out after {0} ms")]
    Timeout(u64),
    /// The turn was cancelled while the tool ran.
    #[error("cancelled")]
    Cancelled,
}

/// Shorthand for tool results.
pub type Result<T> = std::result::Result<T, ToolError>;
