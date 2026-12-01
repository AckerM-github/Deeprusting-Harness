//! Errors raised by the session log.

use std::io;
use std::path::PathBuf;

/// Anything that can go wrong while creating, appending to, or replaying a session.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// Filesystem failure.
    #[error("session io failed: {0}")]
    Io(#[from] io::Error),

    /// A line was not valid JSON or did not match the schema.
    #[error("session log is corrupt at line {line}: {source}")]
    Corrupt {
        /// 1-based line number (the header is line 1).
        line: u64,
        /// Underlying parse error.
        source: serde_json::Error,
    },

    /// A line exceeded the 32 MiB guard.
    #[error("session line is {bytes} bytes, above the {limit} byte limit")]
    LineTooLarge {
        /// Observed length.
        bytes: usize,
        /// Configured limit.
        limit: usize,
    },

    /// The header does not satisfy the schema.
    #[error("invalid session header: {0}")]
    Header(String),

    /// An event does not satisfy the schema or its correlation rules.
    #[error("invalid session event at seq {seq}: {reason}")]
    Event {
        /// Sequence number of the offending event.
        seq: u64,
        /// What is wrong.
        reason: String,
    },

    /// Another writer holds the session lock.
    #[error("session is locked by another writer: {0}")]
    Locked(PathBuf),

    /// The log contains no header line.
    #[error("session log is empty: {0}")]
    Empty(PathBuf),
}

impl SessionError {
    /// Corrupt-log helper.
    pub fn corrupt(line: u64, source: serde_json::Error) -> Self {
        SessionError::Corrupt { line, source }
    }
}

/// Convenience alias.
pub type Result<T> = std::result::Result<T, SessionError>;
