//! Where DeepRusting keeps its data.

use std::path::{Path, PathBuf};

use crate::error::{HeadlessError, Result};

/// Root of the data directory: `DRUST_HOME`, else `~/.drust`.
pub fn data_dir() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("DRUST_HOME") {
        return Ok(PathBuf::from(home));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        return Ok(PathBuf::from(home).join(".drust"));
    }
    Err(HeadlessError::NoHome)
}

/// Session logs live directly under this directory.
pub fn sessions_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("sessions")
}

/// Make sure the session directory exists.
pub fn ensure_sessions_dir(data_dir: &Path) -> Result<PathBuf> {
    let dir = sessions_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
