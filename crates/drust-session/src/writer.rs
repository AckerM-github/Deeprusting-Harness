//! 会话日志的单写者追加路径。
//!
//! 一个会话最多一个写者，用 create_new 创建的锁文件（写者关闭即删除）来保证；
//! 每个事件是一行紧凑 JSON，每次追加（或批量追加）后都 sync，写失败则回滚到
//! 写入前的文件末尾偏移，因此读侧永远看不到写了一半的事件。
//!
//! 本模块不负责读取校验（见 reader）与头信息语义（见 header），只保证“要么整行
//! 落盘、要么不留痕”。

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

/// 单行日志（header 或事件）的硬上限，单位字节。
///
/// 写入与读取两侧都按该值拒绝超长行，从而保证本版本写出的日志本版本一定能读。
pub const MAX_LINE_BYTES: usize = 32 * 1024 * 1024;

/// 唯一允许向会话日志追加的写者。
///
/// 写者在整个生命周期内持有会话锁，Drop 时释放。
pub struct SessionWriter {
    /// 以追加模式打开的日志句柄。
    file: File,
    /// 会话 ID，同时也是日志文件名的主干。
    session: SessionId,
    /// 不可变的第一行。
    header: SessionHeader,
    /// 日志的绝对路径。
    path: PathBuf,
    /// 锁文件路径，Drop 时删除。
    lock_path: PathBuf,
    /// 打开的锁句柄；只要句柄存活，锁就归本写者所有。
    lock: Option<File>,
    /// 最后一个已持久化事件的 seq（空日志为 0）。
    last_seq: u64,
    /// 最后一个已持久化事件的 ts（空日志为 0）。
    last_ts: i64,
}

impl SessionWriter {
    /// 创建全新会话日志并取得它的锁。
    ///
    /// header 先写入临时文件、flush、sync，再 rename 到会话文件上，因此读侧不会
    /// 看到写了一半的 header。
    ///
    /// # Errors
    ///
    /// header 校验失败、锁被其他写者持有（[SessionError::Locked]），或文件操作
    /// 失败时返回错误；初始化失败会上删掉刚创建且已随句柄释放的锁文件。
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

    /// 为追加而重新打开已有会话日志并取得它的锁。
    ///
    /// 打开前先完整读一遍：既要还原 last_seq/last_ts，也要在日志已损坏时拒绝
    /// 继续追加，避免把新事件写到损坏数据之后。
    ///
    /// # Errors
    ///
    /// 日志缺失、损坏、header 与会话 ID 不匹配、锁被占用或打开失败时返回错误。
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

    /// 本写者追加到的会话 ID。
    pub fn session_id(&self) -> &SessionId {
        &self.session
    }

    /// 记录在日志第一行的不可变 header。
    pub fn header(&self) -> &SessionHeader {
        &self.header
    }

    /// 会话日志的绝对路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 最后一个已持久化事件的 seq；日志为空时为 0。
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// 校验、写入并 sync 一个事件；时间戳永不倒退。
    ///
    /// # Errors
    ///
    /// 事件关联 ID 与类型不匹配时返回 [SessionError::Event] 且不写文件；
    /// 写入或 sync 失败时先回滚到原末尾偏移再返回 IO 错误。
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

    /// 校验、写入并 sync 一批事件，seq 连续分配。
    ///
    /// 所有条目都先校验、再序列化，最后才碰文件：任一条目非法或序列化失败都不会
    /// 留下半批数据。整批共用一个时间戳（取当前时间与 last_ts 的较大者），因为
    /// 同一批事件在语义上属于同一瞬间。
    ///
    /// # Errors
    ///
    /// 任一条目校验失败返回 [SessionError::Event] 且不写文件；写入或 sync 失败时
    /// 回滚到原末尾偏移并返回 IO 错误。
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

    /// 构造并校验下一个事件，但不写入。
    fn next_event(&self, ids: EventIds, kind: EventKind) -> Result<Event> {
        let seq = self.last_seq + 1;
        let ts = drust_core::now_ms().max(self.last_ts);
        let event = Event::new(seq, ts, ids, kind);
        event.validate()?;
        Ok(event)
    }

    /// 写入或 sync 失败后尽力回滚到给定偏移。
    ///
    /// 用 set_len 截断而不是重写文件；回滚本身也可能失败，此时错误被忽略，
    /// 但调用方仍会收到最初的 IO 错误——日志已不可信，由上层决定后续处理。
    fn rollback(&mut self, offset: u64) {
        let _ = self.file.set_len(offset);
    }
}

impl Drop for SessionWriter {
    fn drop(&mut self) {
        // 必须先关句柄再删锁文件：Windows 不允许删除仍被打开的文件。
        self.lock = None;
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

/// 原子地持久化 header，并以追加模式打开日志。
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

    // 同一卷内 rename 是原子的：会话文件要么已有完整 header，要么还不存在。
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

/// 创建并占用会话锁；锁已被占用时报告为 [SessionError::Locked]。
///
/// 锁文件内容写入 pid 与毫秒时间戳，只用于排查（判断锁是否属于活进程不在本层
/// 职责内）。create_new 的原子性是互斥的唯一保证。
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

/// 把 header 序列化成一行紧凑 JSON（含结尾换行）。
fn header_line(header: &SessionHeader) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(header)
        .map_err(|err| SessionError::Header(format!("header could not be serialized: {err}")))?;
    check_line_len(line.len())?;
    line.push(b'\n');
    Ok(line)
}

/// 把事件序列化成一行紧凑 JSON（含结尾换行）。
fn event_line(event: &Event) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(event).map_err(|err| SessionError::Event {
        seq: event.seq,
        reason: format!("event could not be serialized: {err}"),
    })?;
    check_line_len(line.len())?;
    line.push(b'\n');
    Ok(line)
}

/// 拒绝本 crate 读侧也会拒绝的超长行。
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

    // 每个测试用独立的进程内计数器区分临时目录，避免并发跑测试时互相踩。
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    /// 系统临时目录下的唯一目录，Drop 时递归删除。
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

    // 创建 → 追加 3 条 → 重新读回：seq 连续、时间戳不倒退、header 原样保留。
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

    // 关闭后重开必须从日志里恢复 last_seq，新事件接着编号而不是从 1 重来。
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

    // 同一会话的第二个写者必须拿到 Locked，且失败不破坏正在写的日志。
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

        // 被拒绝的 create 不得破坏正在使用的会话。
        writer
            .append(step_ids(), EventKind::StepStarted(Empty {}))
            .expect("append after rejected create");
        assert_eq!(writer.last_seq(), 1);
    }

    // 校验失败的事件一行都不该落盘，last_seq 保持原值。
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

    // 批量追加分配连续 seq；空批次是合法的无操作。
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
