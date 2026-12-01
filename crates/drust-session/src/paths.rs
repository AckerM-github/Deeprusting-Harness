//! Where sessions live on disk.
//!
//! Layout under the data directory (default `~/.drust`):
//!
//! ```text
//! <data>/sessions/<session-id>.jsonl        append-only log
//! <data>/sessions/<session-id>.jsonl.lock   single-writer lock
//! <data>/sessions/.<session-id>.jsonl.tmp   header being written
//! ```

use std::path::{Path, PathBuf};

use drust_core::SessionId;

use crate::error::Result;

/// Environment variable that overrides the data directory.
pub const DATA_DIR_ENV: &str = "DRUST_HOME";

/// Directory name used under the user home when the env var is unset.
pub const DATA_DIR_NAME: &str = ".drust";

/// Subdirectory holding session logs.
pub const SESSIONS_SUBDIR: &str = "sessions";

/// Suffix of a session log file.
pub const SESSION_SUFFIX: &str = ".jsonl";

/// Resolve the data directory without touching the filesystem.
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(DATA_DIR_ENV) {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(DATA_DIR_NAME)
}

/// `<data>/sessions`.
pub fn sessions_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(SESSIONS_SUBDIR)
}

/// `<data>/sessions/<id>.jsonl`.
pub fn session_file(dir: &Path, id: &SessionId) -> PathBuf {
    dir.join(format!("{}{SESSION_SUFFIX}", id.as_str()))
}

/// `<data>/sessions/<id>.jsonl.lock`.
pub fn lock_file(dir: &Path, id: &SessionId) -> PathBuf {
    dir.join(format!("{}{SESSION_SUFFIX}.lock", id.as_str()))
}

/// `<data>/sessions/.<id>.jsonl.tmp`.
pub fn header_tmp_file(dir: &Path, id: &SessionId) -> PathBuf {
    dir.join(format!(".{}{SESSION_SUFFIX}.tmp", id.as_str()))
}

/// Create the sessions directory if it does not exist.
pub fn ensure_sessions_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    Ok(())
}

/// List every session log in a directory, newest name order.
pub fn list_session_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    if !dir.exists() {
        return Ok(files);
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(SESSION_SUFFIX) {
            continue;
        }
        files.push(path);
    }
    files.sort();
    Ok(files)
}

/// Recover the session id from a log file name.
pub fn id_from_file(path: &Path) -> Option<SessionId> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(SESSION_SUFFIX)?;
    SessionId::parse(stem).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_flat_and_predictable() {
        let dir = Path::new("D:\\data\\sessions");
        let id = SessionId::parse("session-01234567-89ab-4cde-8f01-234567890abc").unwrap();
        assert_eq!(
            session_file(dir, &id).to_str().unwrap(),
            "D:\\data\\sessions\\session-01234567-89ab-4cde-8f01-234567890abc.jsonl"
        );
        assert!(lock_file(dir, &id)
            .to_str()
            .unwrap()
            .ends_with(".jsonl.lock"));
        assert!(header_tmp_file(dir, &id)
            .to_str()
            .unwrap()
            .ends_with(".session-01234567-89ab-4cde-8f01-234567890abc.jsonl.tmp"));
        assert_eq!(id_from_file(&session_file(dir, &id)), Some(id));
    }
}
