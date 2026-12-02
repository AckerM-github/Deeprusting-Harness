//! Errors raised while loading fixtures.

use std::path::PathBuf;

use thiserror::Error;

/// Everything that can go wrong while turning fixture files into a
/// ReplayProvider.
#[derive(Debug, Error)]
pub enum EvalError {
    /// A fixture file could not be read.
    #[error("fixture io error: {0}")]
    Io(#[from] std::io::Error),
    /// A fixture line is not JSON, or not a recording.
    #[error("fixture {path}: line {line}: {message}")]
    Fixture {
        /// File the bad line came from.
        path: PathBuf,
        /// 1-based line number inside that file.
        line: usize,
        /// What the parser objected to.
        message: String,
    },
}
