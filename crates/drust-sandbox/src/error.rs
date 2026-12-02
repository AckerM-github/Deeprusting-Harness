use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::PathAccess;

/// Every way a sandbox operation can fail.
///
/// The variants are fail-closed: an implementation returns one of them rather
/// than executing without the requested confinement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum SandboxError {
    /// The path is not accessible under the sandbox policy.
    #[error("sandbox denied {access:?} access to {path}: {reason}")]
    Denied {
        /// The path that was refused, as it was handed to the sandbox.
        path: PathBuf,
        /// The access that was requested.
        access: PathAccess,
        /// Human-readable policy reason.
        reason: String,
    },
    /// The child process could not be created.
    #[error("sandbox failed to start process: {message}")]
    Spawn {
        /// Detail of the spawn failure.
        message: String,
    },
    /// The timeout for a command could not be enforced.
    #[error("sandbox command timed out after {0} ms and could not be terminated")]
    Timeout(u64),
    /// The requested combination is not supported on this platform or build.
    #[error("sandbox operation is unsupported: {0}")]
    Unsupported(String),
    /// An operating-system or filesystem operation failed.
    #[error("sandbox I/O error: {0}")]
    Io(String),
}

impl SandboxError {
    /// Build [`SandboxError::Denied`].
    pub fn denied(path: impl Into<PathBuf>, access: PathAccess, reason: impl Into<String>) -> Self {
        Self::Denied {
            path: path.into(),
            access,
            reason: reason.into(),
        }
    }

    /// Build [`SandboxError::Spawn`].
    pub fn spawn(message: impl Into<String>) -> Self {
        Self::Spawn {
            message: message.into(),
        }
    }

    /// Build [`SandboxError::Io`].
    pub fn io(message: impl Into<String>) -> Self {
        Self::Io(message.into())
    }
}

impl From<std::io::Error> for SandboxError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn denied_displays_path_and_access() {
        let error = SandboxError::denied(Path::new("C:\\secret"), PathAccess::Write, "read-only");
        let text = error.to_string();
        assert!(text.contains("C:\\secret"), "{text}");
        assert!(text.contains("Write"), "{text}");
        assert!(text.contains("read-only"), "{text}");
    }

    #[test]
    fn errors_round_trip_through_json() {
        let cases = [
            SandboxError::denied("x", PathAccess::Read, "nope"),
            SandboxError::spawn("no exe"),
            SandboxError::Timeout(300),
            SandboxError::Unsupported("posix only".to_string()),
            SandboxError::io("disk on fire"),
        ];
        for case in cases {
            let json = serde_json::to_string(&case).expect("serialize");
            let back: SandboxError = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(case, back);
        }
    }
}
