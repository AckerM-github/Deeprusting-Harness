//! fork 的行为测试：前缀复制、边界规则、血缘标记、旧日志兼容与原字节不变。
//!
//! 覆盖 fork 的公开契约：复制目标前缀、只允许切在 turn 边界、给源会话追加一条
//! session.forked 标记而不改写旧字节、拒绝未知/加锁/越界会话。不测折叠本身，
//! 只在 fork 后比对视图，证明前缀语义等价。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use drust_core::{Message, MessageSource, Part, RunId, SessionId, StepId, TraceId, TurnId};
use drust_session::{
    fold, fork, paths, read_session, AssistantMessageData, Correlation, Empty, Event, EventIds,
    EventKind, FinishReason, ForkError, MessageData, Origin, RunFinishedData, RunStartedData,
    RunStatus, SessionForkedData, SessionHeader, SessionWriter, TodoData, TodoWrittenData,
    TurnEndedData, TurnReason,
};
use sha2::Digest;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    // 每个测试独占的临时目录；进程内自增编号避免并行测试互相覆盖。
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "drust-session-fork-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn data_dir(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sessions(data_dir: &Path) -> PathBuf {
    paths::sessions_dir(data_dir)
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(&sha2::Sha256::digest(bytes)[..])
}

/// 造一个含两轮完整对话与一次 run 结束的源会话，每轮之后写一条 todo。
fn build_session(data_dir: &Path) -> SessionId {
    let dir = sessions(data_dir);
    let now = drust_core::now_ms();
    let header = SessionHeader::new(SessionId::new(), now, "D:/Code", "standard", Origin::User);
    let mut writer = SessionWriter::create(&dir, header).unwrap();
    let run = RunId::new();
    let trace = TraceId::new();
    let run_ids = EventIds::run(run.clone(), trace.clone());
    writer
        .append(
            run_ids.clone(),
            EventKind::RunStarted(RunStartedData {
                provider: "test-provider".to_string(),
                model: "test-model".to_string(),
            }),
        )
        .unwrap();
    for turn_index in 0..2i64 {
        let ts = now + turn_index * 1_000;
        let turn = TurnId::new();
        let turn_ids = EventIds::turn(run.clone(), turn.clone(), trace.clone());
        writer
            .append(turn_ids.clone(), EventKind::TurnStarted(Empty {}))
            .unwrap();
        let step_ids = EventIds::step(run.clone(), turn.clone(), StepId::new(), trace.clone());
        writer
            .append(step_ids.clone(), EventKind::StepStarted(Empty {}))
            .unwrap();
        writer
            .append(
                step_ids.clone(),
                EventKind::UserMessage(MessageData {
                    message: Message::user(
                        format!("question {turn_index}"),
                        ts,
                        MessageSource::User,
                    ),
                }),
            )
            .unwrap();
        writer
            .append(
                step_ids.clone(),
                EventKind::AssistantMessage(AssistantMessageData {
                    message: Message::assistant(
                        vec![Part::text(format!("answer {turn_index}"))],
                        ts,
                        MessageSource::model("test-provider", "test-model"),
                    ),
                    finish_reason: FinishReason::Stop,
                }),
            )
            .unwrap();
        writer
            .append(step_ids, EventKind::StepEnded(Empty {}))
            .unwrap();
        writer
            .append(
                EventIds::default(),
                EventKind::TodoWritten(TodoWrittenData {
                    todos: vec![TodoData {
                        content: format!("todo {turn_index}"),
                        status: "completed".to_string(),
                    }],
                }),
            )
            .unwrap();
        writer
            .append(
                turn_ids,
                EventKind::TurnEnded(TurnEndedData {
                    reason: TurnReason::Completed,
                }),
            )
            .unwrap();
    }
    writer
        .append(
            run_ids,
            EventKind::RunFinished(RunFinishedData {
                status: RunStatus::Completed,
                reason: TurnReason::Completed,
            }),
        )
        .unwrap();
    writer.session_id().clone()
}

// fork 复制整份前缀、重写 header 血缘字段，并只给源日志追加一条标记（旧字节逐字节不变）。
#[test]
fn fork_copies_the_prefix_and_marks_the_source() {
    let tmp = TempDir::new("copy");
    let source = build_session(tmp.data_dir());
    let dir = sessions(tmp.data_dir());
    let source_file = paths::session_file(&dir, &source);
    let before = fs::read(&source_file).unwrap();
    let loaded = read_session(&dir, source.clone()).unwrap();
    let expected_at = loaded.events.len() as u64;
    assert!(matches!(
        &loaded.events.last().unwrap().kind,
        EventKind::RunFinished(_)
    ));

    let forked_id = fork(tmp.data_dir(), &source, None).unwrap();
    assert_ne!(forked_id, source);

    let forked = read_session(&dir, forked_id.clone()).unwrap();
    assert_eq!(forked.header.parent_id, Some(source.clone()));
    assert_eq!(forked.header.fork_at, Some(expected_at));
    assert_eq!(forked.header.origin, Origin::Fork);
    assert_eq!(forked.header.cwd, loaded.header.cwd);
    assert_eq!(forked.header.preset, loaded.header.preset);
    assert_eq!(forked.events, loaded.events);

    let forked_view = fold(&forked.header, &forked.events);
    let prefix_view = fold(&loaded.header, &loaded.events);
    assert_eq!(forked_view.messages, prefix_view.messages);
    assert_eq!(forked_view.state.todos, prefix_view.state.todos);
    assert_eq!(forked_view.last_seq, prefix_view.last_seq);
    assert_eq!(forked_view.last_message_id, prefix_view.last_message_id);

    // 源日志只多出一条血缘标记：旧字节原样保留，哈希也一致。
    let after = fs::read(&source_file).unwrap();
    assert!(after.len() > before.len());
    assert_eq!(&after[..before.len()], &before[..]);
    assert_eq!(sha256(&after[..before.len()]), sha256(&before));
    let tail = std::str::from_utf8(&after[before.len()..]).unwrap();
    assert!(tail.ends_with("\n"), "{tail:?}");
    assert_eq!(tail.matches("\n").count(), 1, "{tail:?}");

    let marker: Event = serde_json::from_str(tail.trim_end()).unwrap();
    assert_eq!(marker.seq, expected_at + 1);
    match &marker.kind {
        EventKind::SessionForked(data) => {
            assert_eq!(data.from, source.as_str());
            assert_eq!(data.at_event, expected_at);
            assert_eq!(data.new_session, forked_id.as_str());
        }
        other => panic!("expected session.forked, got {}", other.name()),
    }
}

// 指定 turn 边界 fork 时精确复制到该事件为止。
#[test]
fn fork_at_an_explicit_turn_boundary_copies_exactly_that_event() {
    let tmp = TempDir::new("boundary");
    let source = build_session(tmp.data_dir());
    let dir = sessions(tmp.data_dir());
    let loaded = read_session(&dir, source.clone()).unwrap();
    let at = loaded
        .events
        .iter()
        .find(|event| matches!(&event.kind, EventKind::TurnEnded(_)))
        .unwrap()
        .seq;

    let forked_id = fork(tmp.data_dir(), &source, Some(at)).unwrap();
    let forked = read_session(&dir, forked_id).unwrap();
    assert_eq!(forked.header.fork_at, Some(at));
    assert_eq!(forked.events.len() as u64, at);
    assert_eq!(forked.events, loaded.events[..at as usize].to_vec());
}

// 切在 turn 内部或 turn 起点（未结束）都返回 NotABoundary。
#[test]
fn fork_rejects_cuts_inside_a_turn() {
    let tmp = TempDir::new("mid-turn");
    let source = build_session(tmp.data_dir());
    let dir = sessions(tmp.data_dir());
    let loaded = read_session(&dir, source.clone()).unwrap();
    let inside = loaded
        .events
        .iter()
        .find(|event| matches!(&event.kind, EventKind::UserMessage(_)))
        .unwrap()
        .seq;
    let start = loaded
        .events
        .iter()
        .find(|event| matches!(&event.kind, EventKind::TurnStarted(_)))
        .unwrap()
        .seq;

    for cut in [inside, start] {
        match fork(tmp.data_dir(), &source, Some(cut)) {
            Err(ForkError::NotABoundary { at }) => assert_eq!(at, cut),
            other => panic!("expected NotABoundary at {cut}, got {other:?}"),
        }
    }
}

// 0 与超过事件数都返回 OutOfRange，并回传真实长度。
#[test]
fn fork_rejects_out_of_range_events() {
    let tmp = TempDir::new("range");
    let source = build_session(tmp.data_dir());
    let dir = sessions(tmp.data_dir());
    let loaded = read_session(&dir, source.clone()).unwrap();
    let len = loaded.events.len();

    for cut in [0u64, len as u64 + 7] {
        match fork(tmp.data_dir(), &source, Some(cut)) {
            Err(ForkError::OutOfRange { at, len: reported }) => {
                assert_eq!(at, cut);
                assert_eq!(reported, len);
            }
            other => panic!("expected OutOfRange at {cut}, got {other:?}"),
        }
    }
}

// 源会话不存在时返回 UnknownSession。
#[test]
fn fork_rejects_an_unknown_session() {
    let tmp = TempDir::new("unknown");
    let missing = SessionId::new();
    match fork(tmp.data_dir(), &missing, None) {
        Err(ForkError::UnknownSession { id }) => assert_eq!(id, missing),
        other => panic!("expected UnknownSession, got {other:?}"),
    }
}

// 源会话被写者持锁时返回 Locked，而不是继续写。
#[test]
fn fork_reports_a_locked_source() {
    let tmp = TempDir::new("locked");
    let source = build_session(tmp.data_dir());
    let dir = sessions(tmp.data_dir());
    let _guard = SessionWriter::open(&dir, source.clone()).unwrap();
    match fork(tmp.data_dir(), &source, None) {
        Err(ForkError::Locked { id }) => assert_eq!(id, source),
        other => panic!("expected Locked, got {other:?}"),
    }
}

// 缺少 fork 字段的旧 header 仍可读取，fork 相关字段按 None 处理。
#[test]
fn old_header_without_fork_at_field_still_loads() {
    let tmp = TempDir::new("old-header");
    let dir = sessions(tmp.data_dir());
    fs::create_dir_all(&dir).unwrap();
    let id = SessionId::new();
    let header = serde_json::json!({
        "type": "session",
        "schema": 1,
        "id": id.as_str(),
        "created_at": 1,
        "cwd": "D:/Code",
        "preset": "standard",
        "origin": "user",
        "delegation_depth": 0,
    });
    let path = paths::session_file(&dir, &id);
    fs::write(
        &path,
        format!("{}\n", serde_json::to_string(&header).unwrap()),
    )
    .unwrap();

    let loaded = read_session(&dir, id).unwrap();
    assert_eq!(loaded.header.fork_at, None);
    assert_eq!(loaded.header.parent_id, None);
    assert!(loaded.events.is_empty());
}

// 对 fork 再 fork 时 parent_id 指向直接父会话。
#[test]
fn forking_a_fork_points_at_the_immediate_parent() {
    let tmp = TempDir::new("fork-of-fork");
    let source = build_session(tmp.data_dir());
    let dir = sessions(tmp.data_dir());
    let first = fork(tmp.data_dir(), &source, None).unwrap();
    let second = fork(tmp.data_dir(), &first, None).unwrap();

    let loaded = read_session(&dir, second).unwrap();
    assert_eq!(loaded.header.parent_id, Some(first));
    assert!(loaded.header.fork_at.is_some());
}

// session.forked 是 Free 关联事件，name 与 JSON 往返稳定。
#[test]
fn session_forked_is_a_free_event_named_session_forked() {
    let event = EventKind::SessionForked(SessionForkedData {
        from: "session-a".to_string(),
        at_event: 3,
        new_session: "session-b".to_string(),
    });
    assert_eq!(event.name(), "session.forked");
    assert_eq!(event.correlation(), Correlation::Free);
    assert!(!event.needs_run());
    let json = serde_json::to_string(&event).unwrap();
    assert!(json.contains("\"type\":\"session.forked\""), "{json}");
    let back: EventKind = serde_json::from_str(&json).unwrap();
    assert_eq!(back, event);
}
