//! 日志重放：把会话读回成 header 与事件列表。
//!
//! 日志只追加，所以读取就是一次顺序扫描。这里的检查是持久化契约中读侧的一半：
//! 出现 BOM、空行、seq 不连续或 ts 倒退，都说明这份文件不是本版本写出的日志，
//! 因此报错而不是静默接受。
//!
//! 本模块不做修复、不跳行、不截断；容错属于上层策略，日志层只如实拒绝。

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use drust_core::SessionId;

use crate::envelope::Event;
use crate::error::{Result, SessionError};
use crate::header::SessionHeader;
use crate::paths;
use crate::writer::MAX_LINE_BYTES;

/// UTF-8 BOM；本 crate 写出的日志不会以它开头。
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// 从磁盘读回的完整会话。
pub struct LoadedSession {
    /// 第 1 行。
    pub header: SessionHeader,
    /// 第 2 行起的事件，按顺序。
    pub events: Vec<Event>,
    /// 读取来源路径；内存后端为合成路径（`<memory>/<id>`）。
    pub path: PathBuf,
}

/// 进程内内存后端的合成路径：只用于错误信息与展示，不对应任何真实文件。
pub(crate) fn memory_path(id: &SessionId) -> PathBuf {
    PathBuf::from(format!("<memory>/{}", id.as_str()))
}

/// 读取并校验整份会话日志。
///
/// # Errors
///
/// 文件缺失或不可读（IO）、空文件（[SessionError::Empty]）、带 BOM、某行超长、
/// 某行不是合法 JSON（[SessionError::Corrupt]，带 1-based 行号）、事件校验失败、
/// seq 不连续或 ts 倒退（[SessionError::Event]）时返回错误。
pub fn read_session(dir: &Path, id: SessionId) -> Result<LoadedSession> {
    let path = paths::session_file(dir, &id);
    let bytes = std::fs::read(&path)?;
    let (header, events) = parse_lines(&path, &bytes)?;
    Ok(LoadedSession {
        header,
        events,
        path,
    })
}

/// 读取并校验一份已经在内存里的日志字节。
///
/// `header` 必须与字节第 1 行完全一致：不一致说明存储里的元信息与载荷已经分叉，
/// 此时宁可报错，也不要让上层按错误的 header 折叠事件。
///
/// # Errors
///
/// 字节为空、带 BOM、某行超长、某行不是合法 JSON、事件校验失败、seq 不连续、
/// ts 倒退，或解析出的 header 与 `header` 不一致时返回错误。
pub fn read_memory(header: &SessionHeader, bytes: &[u8]) -> Result<LoadedSession> {
    header.validate()?;
    let path = memory_path(&header.id);
    let (parsed, events) = parse_lines(&path, bytes)?;
    if parsed != *header {
        return Err(SessionError::Header(format!(
            "in-memory session header id {} does not match the provided header id {}",
            parsed.id, header.id
        )));
    }
    Ok(LoadedSession {
        header: parsed,
        events,
        path,
    })
}

/// 解析一段日志字节：第 1 行是 header，其后是事件，逐行校验。
fn parse_lines(path: &Path, bytes: &[u8]) -> Result<(SessionHeader, Vec<Event>)> {
    if bytes.is_empty() {
        return Err(SessionError::Empty(path.to_path_buf()));
    }
    if bytes.starts_with(&UTF8_BOM) {
        return Err(bom_error(path));
    }

    let mut lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    // 只有一个结尾换行时它属于最后一行的终止符，不算独立空行；其余空元素都是
    // 真实空行，即日志损坏（后续反序列化会失败并报出行号）。
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }

    let mut lines = lines.into_iter();
    let header_bytes = lines
        .next()
        .ok_or_else(|| SessionError::Empty(path.to_path_buf()))?;
    let header = parse_header(header_bytes, path)?;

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

    Ok((header, events))
}

/// 只读取并校验 header 行。
///
/// 用于在不装载整份日志的前提下探测会话元信息，因此只读第一行、不扫描后续事件。
///
/// # Errors
///
/// 文件缺失或不可读、空文件、带 BOM、行超长或 header 校验失败时返回错误。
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

/// 解析并校验 header 行。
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

/// 拒绝写侧根本不会产出的超长行。
fn check_line_len(line: &[u8]) -> Result<()> {
    if line.len() > MAX_LINE_BYTES {
        return Err(SessionError::LineTooLarge {
            bytes: line.len(),
            limit: MAX_LINE_BYTES,
        });
    }
    Ok(())
}

/// 文件以 BOM 开头时使用的错误。
///
/// 带 BOM 几乎一定是被别的编辑器或工具改写过的文件，直接拒绝以免把 BOM 当成
/// JSON 的第一个字节。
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

    // 中间行坏掉时错误必须给出行号（header 算第 1 行），方便人工定位。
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

    // 0 字节文件既没有 header 也没有事件，两条读取入口都要报 Empty。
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

    // 只读 header 应与完整读取得到同一份 header。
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

    // 带 UTF-8 BOM 的日志在两条读取入口上都要被拒绝。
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

    // seq 出现空洞说明有事件丢失或日志被改写，即便后续事件本身合法也不能接受。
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

    // 超长行必须在 JSON 解析前就被拒，否则垃圾载荷会先吃掉一次解析尝试。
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

        // 写侧本来就不会写出这种行，且载荷是垃圾：长度检查必须先于 JSON 解析。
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
