//! Headless failures.

use thiserror::Error;

/// Anything that stops a headless turn from starting or finishing.
#[derive(Debug, Error)]
pub enum HeadlessError {
    /// Filesystem trouble outside the session log.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// The session log rejected us.
    #[error(transparent)]
    Session(#[from] drust_runtime::drust_session::SessionError),
    /// The provider could not be built.
    #[error(transparent)]
    Provider(#[from] drust_runtime::drust_llm::LlmError),
    /// The loop failed.
    #[error(transparent)]
    Agent(#[from] drust_agent::AgentError),
    /// The tool registry could not be built.
    #[error(transparent)]
    Tools(#[from] drust_runtime::drust_tools::ToolError),
    /// No usable home directory.
    #[error("cannot determine the data directory; set DRUST_HOME")]
    NoHome,
    /// The session id did not parse.
    #[error("invalid session id {0:?}")]
    InvalidSessionId(String),
    /// The session does not exist under the data directory.
    #[error("no session {0}")]
    UnknownSession(String),
    /// The call did not make sense for the session state.
    #[error("{0}")]
    BadUsage(String),
    /// An MCP server could not be configured or reached.
    #[error("mcp: {0}")]
    Mcp(String),
    /// A preset could not be loaded or assembled.
    #[error("preset: {0}")]
    Preset(String),
}

/// Shorthand for headless results.
pub type Result<T> = std::result::Result<T, HeadlessError>;
