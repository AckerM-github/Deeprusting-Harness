//! Loop failures.

use thiserror::Error;

use drust_llm::LlmError;
use drust_session::SessionError;

/// What stops a run from continuing.
#[derive(Debug, Error)]
pub enum AgentError {
    /// The log could not be written or read.
    #[error(transparent)]
    Session(#[from] SessionError),
    /// The provider failed before or during streaming.
    #[error("provider failed: {0}")]
    Provider(#[from] LlmError),
    /// A run was started with nothing to do.
    #[error("a fresh run requires a non-empty prompt")]
    EmptyPrompt,
    /// The turn was cancelled.
    #[error("turn cancelled")]
    Cancelled,
    /// A resume was requested but the log has no unfinished run.
    #[error("no unfinished run to resume")]
    NothingToResume,
}

/// Shorthand for loop results.
pub type Result<T> = std::result::Result<T, AgentError>;
