//! Copying a session prefix into a new session.
//!
//! A fork is a pure log operation: the new log is a copy of the source header
//! (with a fresh id and `parent_id` + `fork_at` pointing back) followed by the
//! source events up to a closed turn boundary. The source log is never
//! rewritten; it only gains one `session.forked` marker so the lineage is
//! visible from the parent as well.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use drust_core::SessionId;
use thiserror::Error;

use crate::envelope::{Event, EventIds};
use crate::error::SessionError;
use crate::event::{EventKind, SessionForkedData};
use crate::header::{Origin, SessionHeader};
use crate::paths;
use crate::reader::read_session;
use crate::writer::{SessionWriter, MAX_LINE_BYTES};

/// Why a fork was refused.
#[derive(Debug, Error)]
pub enum ForkError {
    /// No session with that id exists in the data dir.
    #[error("session {id} not found")]
    UnknownSession {
        /// Id that was asked for.
        id: SessionId,
    },
    /// `at` is not the end of a closed turn.
    #[error("event {at} is not a turn boundary")]
    NotABoundary {
        /// Requested (or defaulted) event seq.
        at: u64,
    },
    /// `at` is outside the log.
    #[error("event {at} is out of range, the session has {len} events")]
    OutOfRange {
        /// Requested event seq.
        at: u64,
        /// Number of events in the source log.
        len: usize,
    },
    /// The source log or its header could not be understood.
    #[error("cannot fork session: {detail}")]
    Corrupt {
        /// What went wrong.
        detail: String,
    },
    /// Another writer holds the source session.
    #[error("session {id} is locked by another writer")]
    Locked {
        /// Session that is locked.
        id: SessionId,
    },
    /// I/O failure while writing the copy.
    #[error("fork I/O failure: {0}")]
    Io(#[from] std::io::Error),
}

/// Copy the closed prefix of `id` into a fresh session and return the new id.
///
/// `at` is a 1-based event seq: the copy holds events `1..=at`. When `at` is
/// absent the fork lands on the last closed turn boundary, which keeps every
/// complete event after the final `turn.ended`. A session that never started a
/// turn can only be forked at `run.finished`, and only while no turn follows it.
///
/// The source session gains a `session.forked` event; the copy starts life
/// with `origin = fork`, `parent_id = id` and `fork_at = at` in its header.
pub fn fork(data_dir: &Path, id: &SessionId, at: Option<u64>) -> Result<SessionId, ForkError> {
    let dir = paths::sessions_dir(data_dir);
    // Take the source lock across snapshot + marker so the copied prefix and
    // the marker describe the same version of the log.
    let mut source =
        SessionWriter::open(&dir, id.clone()).map_err(|err| map_source_error(id, err))?;
    let loaded = read_session(&dir, id.clone()).map_err(|err| map_source_error(id, err))?;

    let at = match at {
        Some(at) => {
            if at == 0 || at > loaded.events.len() as u64 {
                return Err(ForkError::OutOfRange {
                    at,
                    len: loaded.events.len(),
                });
            }
            if !is_boundary(&loaded.events, at as usize) {
                return Err(ForkError::NotABoundary { at });
            }
            at
        }
        None => last_boundary(&loaded.events).ok_or(ForkError::NotABoundary {
            at: loaded.events.len() as u64,
        })?,
    };

    let new_id = SessionId::new();
    let mut header = loaded.header.clone();
    header.id = new_id.clone();
    header.created_at = drust_core::now_ms();
    header.parent_id = Some(id.clone());
    header.fork_at = Some(at);
    header.origin = Origin::Fork;
    header.validate().map_err(|err| ForkError::Corrupt {
        detail: err.to_string(),
    })?;

    let target = paths::session_file(&dir, &new_id);
    if target.exists() {
        return Err(already_exists(&target));
    }
    let tmp = paths::header_tmp_file(&dir, &new_id);
    write_copy(&tmp, &header, &loaded.events[..at as usize])?;
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(ForkError::Io(err));
    }

    let marker = SessionForkedData {
        from: id.as_str().to_string(),
        at_event: at,
        new_session: new_id.as_str().to_string(),
    };
    if let Err(err) = source.append(EventIds::default(), EventKind::SessionForked(marker)) {
        // Do not leave a copy behind that the parent log does not mention.
        let _ = fs::remove_file(&target);
        return Err(map_source_error(id, err));
    }
    Ok(new_id)
}

/// True when copying `events[..len]` yields a log that stops on a closed turn.
///
/// A prefix qualifies when no turn is open at its end and the last turn-scoped
/// event is a `turn.ended`; complete events written between turns (todos,
/// titles, ...) stay on the safe side of the cut. A prefix without any turn
/// only qualifies when it ends on `run.finished` and no turn follows it.
fn is_boundary(events: &[Event], len: usize) -> bool {
    if len == 0 || len > events.len() {
        return false;
    }
    let mut turn_open = false;
    let mut saw_turn = false;
    for event in &events[..len] {
        match &event.kind {
            EventKind::TurnStarted(_) => {
                turn_open = true;
                saw_turn = true;
            }
            EventKind::TurnEnded(_) => {
                turn_open = false;
                saw_turn = true;
            }
            _ => {}
        }
    }
    if turn_open {
        return false;
    }
    if saw_turn {
        return true;
    }
    matches!(&events[len - 1].kind, EventKind::RunFinished(_))
        && !events[len..]
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TurnStarted(_)))
}

/// Seq of the last closed boundary, or `None` when the log has none.
fn last_boundary(events: &[Event]) -> Option<u64> {
    (1..=events.len())
        .rev()
        .find(|len| is_boundary(events, *len))
        .map(|len| len as u64)
}

/// Write the new header plus the copied events, temp file first.
fn write_copy(tmp: &Path, header: &SessionHeader, events: &[Event]) -> Result<(), ForkError> {
    let outcome = write_lines(tmp, header, events);
    if outcome.is_err() {
        let _ = fs::remove_file(tmp);
    }
    outcome
}

/// Same discipline as `SessionWriter::create`: a temp file that is flushed and
/// synced before it is renamed into place, so readers never see half a log.
fn write_lines(tmp: &Path, header: &SessionHeader, events: &[Event]) -> Result<(), ForkError> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(tmp)?;
    let header_line = serde_json::to_vec(header).map_err(corrupt)?;
    check_line(header_line.len())?;
    file.write_all(&header_line)?;
    file.write_all(b"\n")?;
    for event in events {
        let line = serde_json::to_vec(event).map_err(corrupt)?;
        check_line(line.len())?;
        file.write_all(&line)?;
        file.write_all(b"\n")?;
    }
    file.flush()?;
    file.sync_all()?;
    Ok(())
}

fn check_line(bytes: usize) -> Result<(), ForkError> {
    if bytes > MAX_LINE_BYTES {
        return Err(ForkError::Corrupt {
            detail: format!("a copied line is {bytes} bytes, over the {MAX_LINE_BYTES} byte limit"),
        });
    }
    Ok(())
}

fn corrupt(err: serde_json::Error) -> ForkError {
    ForkError::Corrupt {
        detail: err.to_string(),
    }
}

fn already_exists(path: &Path) -> ForkError {
    ForkError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("session file {} already exists", path.display()),
    ))
}

/// Map a source-session error onto the fork surface.
fn map_source_error(id: &SessionId, err: SessionError) -> ForkError {
    match err {
        SessionError::Io(err) if err.kind() == std::io::ErrorKind::NotFound => {
            ForkError::UnknownSession { id: id.clone() }
        }
        SessionError::Io(err) => ForkError::Io(err),
        SessionError::Locked(_) => ForkError::Locked { id: id.clone() },
        other => ForkError::Corrupt {
            detail: other.to_string(),
        },
    }
}
