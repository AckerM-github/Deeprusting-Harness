use thiserror::Error;

/// Errors raised by core value validation.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CoreError {
    /// An id did not match the grammar of its kind.
    #[error("invalid {kind} id {value}: {reason}")]
    InvalidId {
        /// Which id family failed (session/run/turn/step/call/message/trace).
        kind: &'static str,
        /// The offending input, truncated for readability.
        value: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// A message violated a role/part constraint.
    #[error("invalid message {id}: {reason}")]
    InvalidMessage {
        /// Id of the offending message.
        id: String,
        /// What rule was broken.
        reason: String,
    },
}

/// Convenience alias for core results.
pub type Result<T> = std::result::Result<T, CoreError>;
