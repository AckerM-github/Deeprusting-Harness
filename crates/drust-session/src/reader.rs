//! Log replay: read a session back into its header and events.
//!
//! The log is append-only, so reading it is a straight scan. The checks here
//! are the reader's half of the durability contract: a BOM, a short line, a
//! broken sequence, or a backwards timestamp all mean the file is not a log
//! this build wrote, and is reported instead of silently accepted.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use drust_core::SessionId;

use crate::envelope::Event;
use crate::error::{Result, SessionError};
use crate::header::SessionHeader;
use crate::paths;
use crate::writer::MAX_LINE_BYTES;

/// UTF-8 byte order mark; native logs never start with one.
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// A whole session read back from disk.
pub struct LoadedSession {
    /// Line 1.
    pub header: SessionHeader,
    /// Lines 2..n, in order.
    pub events: Vec<Event>,
    /// Path the session was read from.
    pub path: PathBuf,
}

/// Read and verify a whole session log.
pub fn read_session(dir: &Path, id: SessionId) -> Result<LoadedSession> {
    let path = paths::session_file(dir, &id);
    let bytes = std::fs::read(&path)?;
    if bytes.is_empty() {
        return Err(SessionError::Empty(path));
    }
    if bytes.starts_with(&UTF8_BOM) {
        return Err(bom_error(&path));
    }

    let mut lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    // A single trailing newline terminates the last line; it is not an empty
    // line of its own. Any other empty element is a corrupt blank line.
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }

    let mut lines = lines.into_iter();
    let header_bytes = lines
        .next()
        .ok_or_else(|| SessionError::Empty(path.clone()))?;
    let header = parse_header(header_bytes, &path)?;

    let mut events = Vec::new();
    let mut previous_seq = 0u64;
    let mut previous_ts = 0i64;
    for (index, line) in lines.enumerate() {
        let line_no = index as u64 + 2;
        check_line_len(line)?;
        let event: Event =
            serde_json::from_slice(line).map_err(|err| SessionError::corrupt(line_no, err))?;
        event.validate()?;
        if event.seq != previous_seq + 1 {
            return Err(SessionError::Event {
                seq: event.seq,
                reason: format!("seq {} does not follow {previous_seq}", event.seq),
            });
        }
        if event.ts < previous_ts {
            return Err(SessionError::Event {
                seq: event.seq,
                reason: format!("ts {} is before previous ts {previous_ts}", event.ts),
            });
        }
        previous_seq = event.seq;
        previous_ts = event.ts;
        events.push(event);
    }

    Ok(LoadedSession {
        header,
        events,
        path,
    })
}

/// Read and validate only the header line.
pub fn read_header(path: &Path) -> Result<SessionHeader> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut first = Vec::new();
    let read = reader.read_until(b'\n', &mut first)?;
    if read == 0 {
        return Err(SessionError::Empty(path.to_path_buf()));
    }
    if first.starts_with(&UTF8_BOM) {
        return Err(bom_error(path));
    }
    if first.last() == Some(&b'\n') {
        first.pop();
    }
    parse_header(&first, path)
}

/// Parse and validate the header line.
fn parse_header(bytes: &[u8], path: &Path) -> Result<SessionHeader> {
    check_line_len(bytes)?;
    let header: SessionHeader = serde_json::from_slice(bytes).map_err(|err| {
        SessionError::Header(format!(
            "line 1 of {} is not a valid session header: {err}",
            path.display()
        ))
    })?;
    header.validate()?;
    Ok(header)
}

/// Reject a line the writer would never have produced.
fn check_line_len(line: &[u8]) -> Result<()> {
    if line.len() > MAX_LINE_BYTES {
        return Err(SessionError::LineTooLarge {
            bytes: line.len(),
            limit: MAX_LINE_BYTES,
        });
    }
    Ok(())
}

/// The error for a file that starts with a BOM.
fn bom_error(path: &Path) -> SessionError {
    SessionError::Header(format!(
        "session log {} starts with a UTF-8 BOM",
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::EventIds;
    use crate::event::{Empty, EventKind};
    use crate::header::Origin;
    use crate::writer::SessionWriter;
    use drust_core::{RunId, StepId, TraceId, TurnId};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    /// Unique directory under the system temp dir, removed on drop.
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "drust-session-{tag}-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn sessions(&self) -> PathBuf {
            paths::sessions_dir(&self.path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn header() -> SessionHeader {
        let cwd = std::env::current_dir().expect("current dir");
        SessionHeader::new(
            SessionId::new(),
            drust_core::now_ms(),
            cwd.to_string_lossy().into_owned(),
            "standard",
            Origin::User,
        )
    }

    fn step_ids() -> EventIds {
        EventIds::step(RunId::new(), TurnId::new(), StepId::new(), TraceId::new())
    }

    #[test]
    fn corrupt_middle_line_reports_the_right_line_number() {
        let temp = TempDir::new("corrupt");
        let dir = temp.sessions();
        let header = header();
        let id = header.id.clone();

        {
            let mut writer = SessionWriter::create(&dir, header).expect("create writer");
            writer
                .append(step_ids(), EventKind::StepStarted(Empty {}))
                .expect("append first event");
            writer
                .append(step_ids(), EventKind::StepEnded(Empty {}))
                .expect("append second event");
        }

        let path = paths::session_file(&dir, &id);
        let text = std::fs::read_to_string(&path).expect("read log");
        let mut lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(lines.len(), 4, "header + two events + trailing empty");
        lines[2] = "{ this is not json";
        std::fs::write(&path, lines.join("\n")).expect("write corrupted log");

        let err = match read_session(&dir, id) {
            Ok(_) => panic!("a corrupt log must not load"),
            Err(err) => err,
        };
        assert!(
            matches!(err, SessionError::Corrupt { line: 3, .. }),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn empty_file_is_rejected() {
        let temp = TempDir::new("empty");
        let dir = temp.sessions();
        paths::ensure_sessions_dir(&dir).expect("create sessions dir");
        let id = SessionId::new();
        let path = paths::session_file(&dir, &id);
        std::fs::write(&path, b"").expect("write empty file");

        let err = match read_session(&dir, id) {
            Ok(_) => panic!("an empty log must not load"),
            Err(err) => err,
        };
        assert!(
            matches!(err, SessionError::Empty(ref reported) if reported == &path),
            "unexpected error: {err:?}"
        );

        let err = match read_header(&path) {
            Ok(_) => panic!("an empty log has no header"),
            Err(err) => err,
        };
        assert!(matches!(err, SessionError::Empty(_)));
    }

    #[test]
    fn read_header_returns_line_one() {
        let temp = TempDir::new("header");
        let dir = temp.sessions();
        let header = header();

        let writer = SessionWriter::create(&dir, header.clone()).expect("create writer");
        let path = writer.path().to_path_buf();
        drop(writer);

        assert_eq!(read_header(&path).expect("read header"), header);
    }

    #[test]
    fn bom_is_rejected() {
        let temp = TempDir::new("bom");
        let dir = temp.sessions();
        paths::ensure_sessions_dir(&dir).expect("create sessions dir");
        let header = header();
        let id = header.id.clone();
        let path = paths::session_file(&dir, &id);

        let json = serde_json::to_string(&header).expect("serialize header");
        let mut bytes = UTF8_BOM.to_vec();
        bytes.extend_from_slice(json.as_bytes());
        bytes.push(b'\n');
        std::fs::write(&path, bytes).expect("write BOM log");

        let err = match read_session(&dir, id) {
            Ok(_) => panic!("a BOM log must not load"),
            Err(err) => err,
        };
        assert!(matches!(err, SessionError::Header(_)));
        assert!(matches!(read_header(&path), Err(SessionError::Header(_))));
    }

    #[test]
    fn a_sequence_gap_is_rejected() {
        let temp = TempDir::new("seq-gap");
        let dir = temp.sessions();
        let header = header();
        let id = header.id.clone();

        {
            let mut writer = SessionWriter::create(&dir, header).expect("create writer");
            writer
                .append(step_ids(), EventKind::StepStarted(Empty {}))
                .expect("append first event");
            writer
                .append(step_ids(), EventKind::StepEnded(Empty {}))
                .expect("append second event");
        }

        let path = paths::session_file(&dir, &id);
        let text = std::fs::read_to_string(&path).expect("read log");
        let rewritten = text.replacen("\"seq\":2", "\"seq\":7", 1);
        assert_ne!(rewritten, text, "second event line was found");
        std::fs::write(&path, rewritten).expect("write gapped log");

        let err = match read_session(&dir, id) {
            Ok(_) => panic!("a gapped log must not load"),
            Err(err) => err,
        };
        assert!(
            matches!(err, SessionError::Event { seq: 7, .. }),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn an_oversized_line_is_rejected_before_parsing() {
        let temp = TempDir::new("oversized");
        let dir = temp.sessions();
        let header = header();
        let id = header.id.clone();
        let path = paths::session_file(&dir, &id);

        {
            let mut writer = SessionWriter::create(&dir, header).expect("create writer");
            writer
                .append(step_ids(), EventKind::StepStarted(Empty {}))
                .expect("append first event");
        }

        // A line the writer would have refused anyway, with garbage payload:
        // the length check must fire before JSON parsing.
        let mut bytes = std::fs::read(&path).expect("read log");
        bytes.extend(std::iter::repeat_n(b'x', MAX_LINE_BYTES + 1));
        bytes.push(b'\n');
        std::fs::write(&path, bytes).expect("write oversized log");

        let err = match read_session(&dir, id) {
            Ok(_) => panic!("an oversized log must not load"),
            Err(err) => err,
        };
        assert!(
            matches!(err, SessionError::LineTooLarge { bytes, limit } if bytes == MAX_LINE_BYTES + 1 && limit == MAX_LINE_BYTES),
            "unexpected error: {err:?}"
        );
    }
}
