//! Errors raised by telemetry hashing and writing.

use std::io;

/// Anything that can go wrong while hashing or writing telemetry.
#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    /// Filesystem failure.
    #[error("telemetry io failed: {0}")]
    Io(#[from] io::Error),

    /// A record could not be serialized or parsed as JSON.
    #[error("telemetry json failed: {0}")]
    Json(#[from] serde_json::Error),
}

/// Convenience alias for telemetry results.
pub type Result<T> = std::result::Result<T, TelemetryError>;
