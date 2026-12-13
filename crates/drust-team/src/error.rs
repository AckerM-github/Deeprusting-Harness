//! Delegation failures.

use thiserror::Error;

/// Why spawning or running a subagent failed.
#[derive(Debug, Error)]
pub enum TeamError {
    /// The delegation tree is already at its configured maximum depth.
    #[error(
        "subagent depth limit reached: the maximum delegation depth is {max}, so no child session was created"
    )]
    DepthExceeded {
        /// Configured maximum delegation depth.
        max: u32,
    },
    /// The child session log could not be created or written.
    #[error(transparent)]
    Session(#[from] drust_session::SessionError),
    /// The child agent run failed.
    #[error(transparent)]
    Agent(#[from] drust_agent::AgentError),
    /// The sessions directory could not be prepared.
    #[error("could not prepare the sessions directory: {0}")]
    Io(#[from] std::io::Error),
    /// The parent turn was cancelled, so the child was stopped too.
    #[error("the subagent was cancelled together with its parent turn")]
    Cancelled,
    /// The runtime was asked about a name it does not know, or about a
    /// child that already reached a terminal state.
    #[error("no running subagent named {name}")]
    UnknownAgent {
        /// The name the caller used.
        name: String,
    },
}

/// Shorthand for delegation results.
pub type Result<T> = std::result::Result<T, TeamError>;
