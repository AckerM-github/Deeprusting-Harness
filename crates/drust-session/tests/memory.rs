//! 内存后端的行为测试：写入与读取共用同一套解析规则，锁与损坏检测与文件后端一致。
//!
//! 覆盖公开契约：内存写者追加后 `read_memory` 可折叠、同一缓冲的第二个写者报
//! [SessionError::Locked]、坏字节报 Corrupt、header 与 seq 连续；文件后端的回归
//! 由 writer/reader 的单元测试负责。

use std::sync::Arc;

use drust_core::{RunId, SessionId, StepId, TraceId, TurnId};
use drust_session::{
    create_in_memory, fold, open_in_memory, read_memory, Empty, EventIds, EventKind, Origin,
    SessionError, SessionHeader, TodoData, TodoWrittenData,
};

/// 一份合法的会话 header：cwd 用 Windows 绝对路径，避免依赖运行平台。
fn header() -> SessionHeader {
    SessionHeader::new(
        SessionId::new(),
        drust_core::now_ms(),
        "D:/Code",
        "standard",
        Origin::User,
    )
}

/// step 事件的关联 ID。
fn step_ids() -> EventIds {
    EventIds::step(RunId::new(), TurnId::new(), StepId::new(), TraceId::new())
}

// 内存写者追加 3 条事件后，read_memory 能读回并折成同一份视图。
#[test]
fn a_memory_writer_appends_three_events_that_fold() {
    let header = header();
    let id = header.id.clone();
    let (mut writer, bytes) = create_in_memory(header.clone()).expect("create memory writer");
    assert_eq!(writer.session_id(), &id);
    assert_eq!(writer.last_seq(), 0);

    for _ in 0..3 {
        writer
            .append(step_ids(), EventKind::StepStarted(Empty {}))
            .expect("append event");
    }
    assert_eq!(writer.last_seq(), 3);

    let data = bytes.lock().expect("lock bytes");
    let loaded = read_memory(&header, &data).expect("read memory session");
    drop(data);
    assert_eq!(loaded.header, header);
    assert_eq!(
        loaded
            .events
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    let view = fold(&loaded.header, &loaded.events);
    assert_eq!(view.last_seq, 3);
    assert!(view.issues.is_empty(), "{:?}", view.issues);
}

// 同一份缓冲的第二个写者必须报 Locked；第一个写者 Drop 之后才能重开。
#[test]
fn a_second_writer_on_the_same_buffer_is_locked() {
    let header = header();
    let (writer, bytes) = create_in_memory(header.clone()).expect("create memory writer");

    let second = open_in_memory(header.clone(), Arc::clone(&bytes));
    assert!(
        matches!(second, Err(SessionError::Locked(_))),
        "a second writer must be rejected"
    );

    drop(writer);
    let reopened = open_in_memory(header, bytes).expect("reopen after the writer drops");
    assert_eq!(reopened.last_seq(), 0);
}

// 坏字节必须在读侧被拒，而不是让上层按损坏日志折叠。
#[test]
fn corrupt_memory_bytes_are_rejected() {
    let header = header();
    let (writer, bytes) = create_in_memory(header.clone()).expect("create memory writer");
    drop(writer);
    bytes
        .lock()
        .expect("lock bytes")
        .extend_from_slice(b"{ this is not json\n");

    let err = match read_memory(&header, &bytes.lock().expect("lock bytes")) {
        Ok(_) => panic!("a corrupt buffer must not load"),
        Err(err) => err,
    };
    assert!(
        matches!(err, SessionError::Corrupt { line: 2, .. }),
        "unexpected error: {err:?}"
    );
    assert!(matches!(
        open_in_memory(header, bytes),
        Err(SessionError::Corrupt { line: 2, .. })
    ));
}

// create_in_memory 先写 header 行，批量追加分配连续 seq，且与读回的字节一致。
#[test]
fn create_in_memory_keeps_the_header_and_sequence_contiguous() {
    let header = header();
    let (mut writer, bytes) = create_in_memory(header.clone()).expect("create memory writer");

    let first_line = {
        let data = bytes.lock().expect("lock bytes");
        let text = String::from_utf8(data.clone()).expect("memory log is utf-8");
        text.lines().next().expect("header line").to_string()
    };
    assert_eq!(
        first_line,
        serde_json::to_string(&header).expect("header json")
    );

    let recorded = writer
        .append_batch(vec![
            (step_ids(), EventKind::StepStarted(Empty {})),
            (step_ids(), EventKind::StepEnded(Empty {})),
            (
                EventIds::default(),
                EventKind::TodoWritten(TodoWrittenData {
                    todos: vec![TodoData {
                        content: "todo".to_string(),
                        status: "pending".to_string(),
                    }],
                }),
            ),
        ])
        .expect("append batch");
    assert_eq!(
        recorded.iter().map(|event| event.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    let loaded = {
        let data = bytes.lock().expect("lock bytes");
        read_memory(&header, &data).expect("read memory session")
    };
    assert_eq!(loaded.header, header);
    assert_eq!(loaded.events, recorded);
}

// 重开内存写者时从缓冲里的最后一条事件恢复编号，而不是从 1 重来。
#[test]
fn open_in_memory_continues_numbering_after_the_writer_drops() {
    let header = header();
    let (mut writer, bytes) = create_in_memory(header.clone()).expect("create memory writer");
    for _ in 0..2 {
        writer
            .append(step_ids(), EventKind::StepStarted(Empty {}))
            .expect("append event");
    }
    drop(writer);

    let mut reopened = open_in_memory(header, Arc::clone(&bytes)).expect("reopen memory writer");
    assert_eq!(reopened.last_seq(), 2);
    let event = reopened
        .append(step_ids(), EventKind::StepEnded(Empty {}))
        .expect("append after reopen");
    assert_eq!(event.seq, 3);
    assert_eq!(reopened.last_seq(), 3);
}
