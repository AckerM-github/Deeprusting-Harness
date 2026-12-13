//! Reading the data directory: listing sessions and locating their logs.

use std::path::Path;

use serde::Serialize;

use drust_core::SessionId;
use drust_runtime::drust_session::{fold, read_session, Origin};

use crate::error::{HeadlessError, Result};

/// One row of the session list.
#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    /// Session id.
    pub id: String,
    /// Creation time, epoch milliseconds.
    pub created_at: i64,
    /// Working directory the session was created in.
    pub cwd: String,
    /// Preset the session runs.
    pub preset: String,
    /// How it was created.
    pub origin: String,
    /// Number of durable messages.
    pub messages: usize,
    /// Highest seq.
    pub last_seq: u64,
    /// Title, when one was recorded.
    pub title: Option<String>,
    /// Path to the log.
    pub path: String,
}

/// List every readable session under the data directory, newest first.
/// Fork a session at a turn boundary, returning the new session id.
///
/// The source log is never modified except for one `session.forked` record,
/// so a fork is auditable and the original stays replayable.
pub fn fork_session(data_dir: &Path, session: &str, at: Option<u64>) -> Result<String> {
    let id = SessionId::parse(session)
        .map_err(|_| HeadlessError::InvalidSessionId(session.to_string()))?;
    let new_id =
        drust_runtime::drust_session::fork(data_dir, &id, at).map_err(|err| match err {
            drust_runtime::drust_session::ForkError::UnknownSession { .. } => {
                HeadlessError::UnknownSession(session.to_string())
            }
            other => HeadlessError::BadUsage(format!("fork failed: {other}")),
        })?;
    Ok(new_id.to_string())
}
pub fn list_sessions(data_dir: &Path) -> Result<Vec<SessionSummary>> {
    let dir = crate::paths::sessions_dir(data_dir);
    let mut summaries = Vec::new();
    if !dir.exists() {
        return Ok(summaries);
    }
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(id) = SessionId::parse(stem) else {
            continue;
        };
        // A session we cannot read is still worth showing; skip its detail.
        match read_session(&dir, id.clone()) {
            Ok(loaded) => {
                // Subagent sessions are real logs, but they belong to the
                // delegation tree, not to the sidebar: the parent tool result
                // and the inspector are where they are surfaced.
                if loaded.header.origin == drust_runtime::drust_session::Origin::Subagent {
                    continue;
                }
                let view = fold(&loaded.header, &loaded.events);
                summaries.push(SessionSummary {
                    id: id.to_string(),
                    created_at: loaded.header.created_at,
                    cwd: loaded.header.cwd.clone(),
                    preset: loaded.header.preset.clone(),
                    origin: origin_name(loaded.header.origin),
                    messages: view.messages.len(),
                    last_seq: view.last_seq,
                    title: view
                        .state
                        .title
                        .clone()
                        .or_else(|| crate::view::derive_title(&view.messages)),
                    path: loaded.path.display().to_string(),
                });
            }
            Err(_) => continue,
        }
    }
    summaries.sort_by_key(|summary| std::cmp::Reverse(summary.created_at));
    Ok(summaries)
}

/// Find an existing session by its textual id.
pub fn session_path(data_dir: &Path, id: &str) -> Result<(SessionId, std::path::PathBuf)> {
    let parsed =
        SessionId::parse(id).map_err(|_| HeadlessError::InvalidSessionId(id.to_string()))?;
    let path = crate::paths::sessions_dir(data_dir).join(format!("{parsed}.jsonl"));
    if !path.exists() {
        return Err(HeadlessError::UnknownSession(id.to_string()));
    }
    Ok((parsed, path))
}

fn origin_name(origin: Origin) -> String {
    match origin {
        Origin::User => "user",
        Origin::Headless => "headless",
        Origin::Subagent => "subagent",
        Origin::Fork => "fork",
        Origin::Schedule => "schedule",
    }
    .to_string()
}
