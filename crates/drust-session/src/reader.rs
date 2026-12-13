//! 日志重放：把会话读回成 header 与事件列表。
//!
//! 日志只追加，所以读取就是一次顺序扫描。这里的检查是持久化契约中读侧的一半：
//! 出现 BOM、空行、seq 不连续或 ts 倒退，都说明这份文件不是本版本写出的日志，
//! 因此报错而不是静默接受。
//!
//! 唯一的例外是未知事件类型：新版本可能追加旧版本不认识的事件，日志是唯一事实
//! 来源，回滚后仍要能打开会话，所以这类行被跳过、记进 [LoadedSession] 的 skipped
//! 并发出一条告警；其余损坏仍然如实拒绝，不做修复、不截断。

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use drust_core::SessionId;
use serde::Deserialize;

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
    /// 被跳过的未知事件类型，按出现顺序；旧版本 reader 读新版本日志时非空。
    pub skipped: Vec<SkippedEvent>,
    /// 读取来源路径；内存后端为合成路径（`<memory>/<id>`）。
    pub path: PathBuf,
}

/// 读取时被跳过的一条未知事件。
///
/// 新版本写出的日志里可能有旧版本不认识的事件类型；日志是唯一事实来源，所以读侧
/// 不因此拒绝整份会话，而是跳过该行并把它记下来，供上层提示"这份日志更新的版本写的"。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedEvent {
    /// 该事件在日志里的 seq，用来向用户指出跳过了哪一行。
    pub seq: u64,
    /// 日志里原样写出的 `type` 标签。
    pub event_type: String,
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
    let (header, events, skipped) = parse_lines(&path, &bytes)?;
    Ok(LoadedSession {
        header,
        events,
        skipped,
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
    let (parsed, events, skipped) = parse_lines(&path, bytes)?;
    if parsed != *header {
        return Err(SessionError::Header(format!(
            "in-memory session header id {} does not match the provided header id {}",
            parsed.id, header.id
        )));
    }
    Ok(LoadedSession {
        header: parsed,
        events,
        skipped,
        path,
    })
}

/// 解析一段日志字节：第 1 行是 header，其后是事件，逐行校验。
fn parse_lines(
    path: &Path,
    bytes: &[u8],
) -> Result<(SessionHeader, Vec<Event>, Vec<SkippedEvent>)> {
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
    let mut skipped = Vec::new();
    let mut previous_seq = 0u64;
    let mut previous_ts = 0i64;
    for (index, line) in lines.enumerate() {
        let line_no = index as u64 + 2;
        check_line_len(line)?;
        match serde_json::from_slice::<Event>(line) {
            Ok(event) => {
                event.validate()?;
                check_continuity(event.seq, event.ts, previous_seq, previous_ts)?;
                previous_seq = event.seq;
                previous_ts = event.ts;
                events.push(event);
            }
            Err(err) => {
                // 只有"未知事件类型"才允许跳过；已知类型的数据损坏继续按 Corrupt 报错。
                let Some(unknown) = unknown_event(line, &err) else {
                    return Err(SessionError::corrupt(line_no, err));
                };
                check_continuity(unknown.seq, unknown.ts, previous_seq, previous_ts)?;
                previous_seq = unknown.seq;
                previous_ts = unknown.ts;
                tracing::warn!(
                    session = %path.display(),
                    seq = unknown.seq,
                    event_type = %unknown.event_type,
                    "skipping a session event written by a newer version"
                );
                skipped.push(SkippedEvent {
                    seq: unknown.seq,
                    event_type: unknown.event_type,
                });
            }
        }
    }

    Ok((header, events, skipped))
}

/// 一条无法按当前事件集反序列化的未知事件；只保留定位所需的字段。
struct UnknownEvent {
    seq: u64,
    ts: i64,
    event_type: String,
}

/// seq 连续、ts 不倒退是日志的持久化不变量；被跳过的事件同样要满足它们，
/// 否则跳过的就可能是"被篡改的日志"而不是"更新版本写的事件"。
fn check_continuity(seq: u64, ts: i64, previous_seq: u64, previous_ts: i64) -> Result<()> {
    if seq != previous_seq + 1 {
        return Err(SessionError::Event {
            seq,
            reason: format!("seq {seq} does not follow {previous_seq}"),
        });
    }
    if ts < previous_ts {
        return Err(SessionError::Event {
            seq,
            reason: format!("ts {ts} is before previous ts {previous_ts}"),
        });
    }
    Ok(())
}

/// 从一次失败的反序列化里识别"未知事件类型"。
///
/// 判据有两条：serde 报的是未知标签，且这一行确实是事件信封（seq/ts 是数字、`type`
/// 是字符串、`data` 是对象）。已知类型的数据损坏走不到这里，仍由调用方报 Corrupt，
/// 兼容策略不会把真正的损坏静默吞掉。
fn unknown_event(line: &[u8], err: &serde_json::Error) -> Option<UnknownEvent> {
    if !err.to_string().contains("unknown variant") {
        return None;
    }
    #[derive(Deserialize)]
    struct Probe {
        seq: u64,
        ts: i64,
        #[serde(rename = "type")]
        event_type: String,
        data: serde_json::Value,
    }
    let probe: Probe = serde_json::from_slice(line).ok()?;
    // 事件载荷一定序列化成对象；`data` 不是对象说明这不是一份合法事件，别当成未知事件放过。
    if !probe.data.is_object() {
        return None;
    }
    Some(UnknownEvent {
        seq: probe.seq,
        ts: probe.ts,
        event_type: probe.event_type,
    })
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

    // 旧版本 reader 读新版本日志：未知事件类型被跳过，不阻断整份会话，并记进 skipped 供上层提示。
    #[test]
    fn an_unknown_event_type_is_skipped_and_reported() {
        let temp = TempDir::new("unknown-event");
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
        // 未知事件的 ts 复用第一条事件的 ts：既满足不倒退，也不影响后面已知事件的校验。
        let first_ts = read_session(&dir, id.clone())
            .expect("load the original log")
            .events[0]
            .ts;
        let text = std::fs::read_to_string(&path).expect("read log");
        let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        assert_eq!(lines.len(), 4, "header + two events + trailing empty");
        let unknown = format!(
            r#"{{"seq":2,"ts":{first_ts},"type":"future.session","data":{{"note":"from a newer version"}}}}"#
        );
        // 第二条已知事件跟着挪到 seq 3，让跳过之后仍然连续。
        lines[2] = lines[2].replacen("\"seq\":2", "\"seq\":3", 1);
        let rewritten = format!("{}\n{}\n{}\n{}", lines[0], lines[1], unknown, lines[2]);
        std::fs::write(&path, rewritten).expect("write log with an unknown event");

        let loaded = read_session(&dir, id).expect("an unknown event must not block the log");
        assert_eq!(loaded.events.len(), 2);
        assert_eq!(loaded.skipped.len(), 1);
        assert_eq!(
            loaded.skipped[0],
            SkippedEvent {
                seq: 2,
                event_type: "future.session".to_string(),
            }
        );
        assert_eq!(loaded.events[0].seq, 1);
        assert_eq!(loaded.events[1].seq, 3);
    }

    // 反向测试：未知类型可以跳过，已知类型的数据损坏仍必须报错，兼容策略不能吞掉真正的损坏。
    #[test]
    fn a_corrupt_known_event_is_still_rejected() {
        let temp = TempDir::new("corrupt-known");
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
        // 只破坏第二条事件（step.ended）的载荷，第一条保持合法，错误行号才可预期。
        let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        assert_eq!(lines.len(), 4, "header + two events + trailing empty");
        lines[2] = lines[2].replacen("\"data\":{}", "\"data\":7", 1);
        assert_ne!(
            lines[2],
            text.split('\n').nth(2).unwrap(),
            "step.ended payload was found"
        );
        std::fs::write(&path, lines.join("\n")).expect("write payload-corrupted log");

        let err = match read_session(&dir, id) {
            Ok(_) => panic!("a known event with a corrupt payload must not load"),
            Err(err) => err,
        };
        assert!(
            matches!(err, SessionError::Corrupt { line: 3, .. }),
            "unexpected error: {err:?}"
        );
    }

    // 被跳过的未知事件也受 seq 连续性约束：空洞说明日志被改写，不能借"未知事件"之名放过。
    #[test]
    fn a_gap_around_a_skipped_event_is_still_rejected() {
        let temp = TempDir::new("skipped-gap");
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
        let first_ts = read_session(&dir, id.clone())
            .expect("load the original log")
            .events[0]
            .ts;
        let text = std::fs::read_to_string(&path).expect("read log");
        let lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        assert_eq!(lines.len(), 4, "header + two events + trailing empty");
        // seq 5 紧跟 seq 1：中间有空洞，未知事件也一样要报错。
        let unknown = format!(r#"{{"seq":5,"ts":{first_ts},"type":"future.session","data":{{}}}}"#);
        let rewritten = format!("{}\n{}\n{}\n{}", lines[0], lines[1], unknown, lines[2]);
        std::fs::write(&path, rewritten).expect("write gapped log with an unknown event");

        let err = match read_session(&dir, id) {
            Ok(_) => panic!("a gap around a skipped event must not load"),
            Err(err) => err,
        };
        assert!(
            matches!(err, SessionError::Event { seq: 5, .. }),
            "unexpected error: {err:?}"
        );
    }
}
