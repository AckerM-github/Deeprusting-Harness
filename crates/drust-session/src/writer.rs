//! Single-writer append path for the session log.
//!
//! One session has at most one writer, enforced by a lock file created with
//! create_new. Every event is one compact JSON line; the file is synced after
//! each append (or batch) and a failed write is rolled back to the previous end
//! offset, so a reader never observes a half-written event.

use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use drust_core::SessionId;

use crate::envelope::{Event, EventIds};
use crate::error::{Result, SessionError};
use crate::event::EventKind;
use crate::header::SessionHeader;
use crate::paths;
use crate::reader::read_session;

/// Hard cap on a single log line (header or event), in bytes.
///
/// Enforced on both write and read so a log this build produces is always
/// readable by it.
pub const MAX_LINE_BYTES: usize = 32 * 1024 * 1024;

/// The one writer allowed to append to a session log.
///
/// The writer owns the session lock for its whole lifetime and releases it when
/// dropped.
pub struct SessionWriter {
    /// Append-mode handle to the log.
    file: File,
    /// Id of the session, also the log's filename stem.
    session: SessionId,
    /// Immutable first line.
    header: SessionHeader,
    /// Absolute path of the log.
    path: PathBuf,
    /// Path of the lock file, removed on drop.
    lock_path: PathBuf,
    /// Open lock handle. Keeping the handle alive is what holds the lock.
    lock: Option<File>,
    /// Sequence number of the last durable event (0 for an empty log).
    last_seq: u64,
    /// Timestamp of the last durable event (0 for an empty log).
    last_ts: i64,
}

impl SessionWriter {
    /// Create a brand-new session log and take its lock.
    ///
    /// The header is written to a temporary file, flushed, synced, and renamed
    /// onto the session file, so a reader never sees a partial header.
    pub fn create(dir: &Path, header: SessionHeader) -> Result<Self> {
        paths::ensure_sessions_dir(dir)?;
        header.validate()?;

        let id = header.id.clone();
        let lock_path = paths::lock_file(dir, &id);
        let lock = acquire_lock(&lock_path)?;

        match initialize(dir, &lock_path, header, lock) {
            Ok(writer) => Ok(writer),
            Err(err) => {
                // The lock handle was dropped on initialization failure; remove
                // the now-unheld lock file so the id is usable again.
                let _ = std::fs::remove_file(&lock_path);
                Err(err)
            }
        }
    }

    /// Reopen an existing session log for appending and take its lock.
    pub fn open(dir: &Path, id: SessionId) -> Result<Self> {
        let loaded = read_session(dir, id.clone())?;
        if loaded.header.id != id {
            return Err(SessionError::Header(format!(
                "session file header id {} does not match requested {}",
                loaded.header.id, id
            )));
        }

        let path = paths::session_file(dir, &id);
        let lock_path = paths::lock_file(dir, &id);
        let lock = acquire_lock(&lock_path)?;
        let file = match OpenOptions::new().append(true).open(&path) {
            Ok(file) => file,
            Err(err) => {
                let _ = std::fs::remove_file(&lock_path);
                return Err(SessionError::Io(err));
            }
        };

        let last = loaded.events.last();
        Ok(Self {
            file,
            session: id,
            header: loaded.header,
            path,
            lock_path,
            lock: Some(lock),
            last_seq: last.map_or(0, |event| event.seq),
            last_ts: last.map_or(0, |event| event.ts),
        })
    }

    /// Id of the session this writer appends to.
    pub fn session_id(&self) -> &SessionId {
        &self.session
    }

    /// The immutable header recorded as the log's first line.
    pub fn header(&self) -> &SessionHeader {
        &self.header
    }

    /// Absolute path of the session log.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Sequence number of the last durable event; 0 when the log is empty.
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// Validate, write, and sync one event. Timestamps never go backwards.
    pub fn append(&mut self, ids: EventIds, kind: EventKind) -> Result<Event> {
        let event = self.next_event(ids, kind)?;
        let line = event_line(&event)?;
        let start = self.file.seek(SeekFrom::End(0))?;

        if let Err(err) = self.file.write_all(&line) {
            self.rollback(start);
            return Err(SessionError::Io(err));
        }
        if let Err(err) = self.file.sync_data() {
            self.rollback(start);
            return Err(SessionError::Io(err));
        }

        self.last_seq = event.seq;
        self.last_ts = event.ts;
        Ok(event)
    }

    /// Validate, write, and sync several events with contiguous sequence
    /// numbers. All items are validated before anything is written.
    pub fn append_batch(&mut self, items: Vec<(EventIds, EventKind)>) -> Result<Vec<Event>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let mut events = Vec::with_capacity(items.len());
        let mut seq = self.last_seq;
        let ts = drust_core::now_ms().max(self.last_ts);
        for (ids, kind) in items {
            seq += 1;
            let event = Event::new(seq, ts, ids, kind);
            event.validate()?;
            events.push(event);
        }

        // Serialize everything before touching the file: a formatting failure
        // must not leave a partial batch behind.
        let mut lines = Vec::with_capacity(events.len());
        for event in &events {
            lines.push(event_line(event)?);
        }

        let start = self.file.seek(SeekFrom::End(0))?;
        for line in &lines {
            if let Err(err) = self.file.write_all(line) {
                self.rollback(start);
                return Err(SessionError::Io(err));
            }
        }
        if let Err(err) = self.file.sync_data() {
            self.rollback(start);
            return Err(SessionError::Io(err));
        }

        self.last_seq = seq;
        self.last_ts = ts;
        Ok(events)
    }

    /// Build and validate the next event without writing it.
    fn next_event(&self, ids: EventIds, kind: EventKind) -> Result<Event> {
        let seq = self.last_seq + 1;
        let ts = drust_core::now_ms().max(self.last_ts);
        let event = Event::new(seq, ts, ids, kind);
        event.validate()?;
        Ok(event)
    }

    /// Best-effort rollback to an offset after a failed write or sync.
    fn rollback(&mut self, offset: u64) {
        let _ = self.file.set_len(offset);
    }
}

impl Drop for SessionWriter {
    fn drop(&mut self) {
        // Close the handle before unlinking: Windows refuses to delete a file
        // that still has an open handle.
        self.lock = None;
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

/// Persist the header atomically and open the log for appending.
fn initialize(
    dir: &Path,
    lock_path: &Path,
    header: SessionHeader,
    lock: File,
) -> Result<SessionWriter> {
    let id = header.id.clone();
    let path = paths::session_file(dir, &id);
    let tmp_path = paths::header_tmp_file(dir, &id);

    let line = header_line(&header)?;
    let mut tmp = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp_path)?;
    tmp.write_all(&line)?;
    tmp.flush()?;
    tmp.sync_all()?;
    drop(tmp);

    // Rename is atomic on the same volume; the session file either has the
    // complete header or does not exist yet.
    std::fs::rename(&tmp_path, &path)?;

    let file = OpenOptions::new().append(true).open(&path)?;
    Ok(SessionWriter {
        file,
        session: id,
        header,
        path,
        lock_path: lock_path.to_path_buf(),
        lock: Some(lock),
        last_seq: 0,
        last_ts: 0,
    })
}

/// Create and claim the session lock, or report it as held elsewhere.
fn acquire_lock(lock_path: &Path) -> Result<File> {
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(lock_path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(SessionError::Locked(lock_path.to_path_buf()));
        }
        Err(err) => return Err(SessionError::Io(err)),
    };

    let payload = format!("{} {}", std::process::id(), drust_core::now_ms());
    if let Err(err) = file.write_all(payload.as_bytes()) {
        drop(file);
        let _ = std::fs::remove_file(lock_path);
        return Err(SessionError::Io(err));
    }
    Ok(file)
}

/// Serialize the header as one compact line.
fn header_line(header: &SessionHeader) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(header)
        .map_err(|err| SessionError::Header(format!("header could not be serialized: {err}")))?;
    check_line_len(line.len())?;
    line.push(b'\n');
    Ok(line)
}

/// Serialize an event as one compact line.
fn event_line(event: &Event) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(event).map_err(|err| SessionError::Event {
        seq: event.seq,
        reason: format!("event could not be serialized: {err}"),
    })?;
    check_line_len(line.len())?;
    line.push(b'\n');
    Ok(line)
}

/// Reject a line that this crate's reader would refuse.
fn check_line_len(bytes: usize) -> Result<()> {
    if bytes > MAX_LINE_BYTES {
        return Err(SessionError::LineTooLarge {
            bytes,
            limit: MAX_LINE_BYTES,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Empty;
    use crate::header::Origin;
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
    fn create_append_and_read_round_trip() {
        let temp = TempDir::new("roundtrip");
        let dir = temp.sessions();
        let header = header();
        let id = header.id.clone();
        let path = paths::session_file(&dir, &id);

        let mut writer = SessionWriter::create(&dir, header.clone()).expect("create writer");
        assert_eq!(writer.session_id(), &id);
        assert_eq!(writer.header(), &header);
        assert_eq!(writer.path(), path.as_path());
        assert_eq!(writer.last_seq(), 0);

        let mut recorded = Vec::new();
        for _ in 0..3 {
            recorded.push(
                writer
                    .append(step_ids(), EventKind::StepStarted(Empty {}))
                    .expect("append event"),
            );
        }
        assert_eq!(writer.last_seq(), 3);
        assert_eq!(
            recorded.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );

        let loaded = read_session(&dir, id.clone()).expect("read session");
        assert_eq!(loaded.header, header);
        assert_eq!(loaded.path, path);
        assert_eq!(loaded.events, recorded);
        assert_eq!(
            loaded
                .events
                .iter()
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(loaded
            .events
            .windows(2)
            .all(|pair| pair[0].ts <= pair[1].ts));
    }

    #[test]
    fn open_continues_numbering_after_reopen() {
        let temp = TempDir::new("reopen");
        let dir = temp.sessions();
        let header = header();
        let id = header.id.clone();
        let path = paths::session_file(&dir, &id);

        {
            let mut writer = SessionWriter::create(&dir, header).expect("create writer");
            for _ in 0..3 {
                writer
                    .append(step_ids(), EventKind::StepStarted(Empty {}))
                    .expect("append event");
            }
        }

        let mut writer = SessionWriter::open(&dir, id.clone()).expect("reopen session");
        assert_eq!(writer.session_id(), &id);
        assert_eq!(writer.path(), path.as_path());
        assert_eq!(writer.last_seq(), 3);

        let event = writer
            .append(step_ids(), EventKind::StepEnded(Empty {}))
            .expect("append after reopen");
        assert_eq!(event.seq, 4);
        assert_eq!(writer.last_seq(), 4);
        drop(writer);

        let loaded = read_session(&dir, id).expect("read session");
        assert_eq!(loaded.events.len(), 4);
        assert_eq!(loaded.events[3].seq, 4);
    }

    #[test]
    fn second_create_on_a_live_session_is_locked() {
        let temp = TempDir::new("locked");
        let dir = temp.sessions();
        let header = header();
        let id = header.id.clone();
        let lock_path = paths::lock_file(&dir, &id);

        let mut writer = SessionWriter::create(&dir, header.clone()).expect("create writer");
        let second = SessionWriter::create(&dir, header);
        assert!(
            matches!(second, Err(SessionError::Locked(ref held)) if held == &lock_path),
            "second create must fail with Locked"
        );

        // The rejected create must not clobber the live session.
        writer
            .append(step_ids(), EventKind::StepStarted(Empty {}))
            .expect("append after rejected create");
        assert_eq!(writer.last_seq(), 1);
    }

    #[test]
    fn invalid_event_is_rejected_before_writing() {
        let temp = TempDir::new("invalid");
        let dir = temp.sessions();
        let header = header();
        let id = header.id.clone();

        let mut writer = SessionWriter::create(&dir, header).expect("create writer");
        let err = writer
            .append(EventIds::default(), EventKind::StepStarted(Empty {}))
            .unwrap_err();
        assert!(
            matches!(err, SessionError::Event { seq: 1, .. }),
            "unexpected error: {err:?}"
        );
        assert_eq!(writer.last_seq(), 0);

        let loaded = read_session(&dir, id).expect("read session");
        assert!(loaded.events.is_empty());
    }

    #[test]
    fn append_batch_allocates_contiguous_sequences() {
        let temp = TempDir::new("batch");
        let dir = temp.sessions();
        let header = header();
        let id = header.id.clone();

        let mut writer = SessionWriter::create(&dir, header).expect("create writer");
        assert!(writer
            .append_batch(Vec::new())
            .expect("empty batch")
            .is_empty());
        assert_eq!(writer.last_seq(), 0);

        let recorded = writer
            .append_batch(vec![
                (step_ids(), EventKind::StepStarted(Empty {})),
                (step_ids(), EventKind::StepEnded(Empty {})),
                (step_ids(), EventKind::StepStarted(Empty {})),
            ])
            .expect("append batch");
        assert_eq!(
            recorded.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(writer.last_seq(), 3);
        assert!(recorded.windows(2).all(|pair| pair[0].ts <= pair[1].ts));

        let loaded = read_session(&dir, id).expect("read session");
        assert_eq!(loaded.events, recorded);
    }
}
