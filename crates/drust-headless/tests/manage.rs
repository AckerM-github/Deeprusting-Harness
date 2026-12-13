//! 会话删除与重命名的集成测试：全部基于真实落盘的日志。
//!
//! 每个 fixture 都用真实的 [`SessionWriter`] 写入、再经真实 fold 读回，因此这里
//! 验证的是桌面端与 CLI 共用的一份字节语义（只追加、不重写），而不是内存里的假数据。

use std::path::{Path, PathBuf};

use drust_core::{Message, MessageSource, RunId, SessionId, StepId, TraceId, TurnId};
use drust_headless::{delete_session, load_view, rename_session, HeadlessError};
use drust_runtime::drust_session::event::EventKind;
use drust_runtime::drust_session::{
    read_session, EventIds, MessageData, Origin, SessionHeader, SessionWriter,
};

/// 数据目录下的 sessions 目录。
fn sessions_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("sessions")
}

/// 建一个会话日志：创建时间固定，preset 固定为 standard。
fn create_session(data_dir: &Path) -> SessionWriter {
    let dir = sessions_dir(data_dir);
    let header = SessionHeader::new(
        SessionId::new(),
        1_700_000_000_000,
        data_dir.display().to_string(),
        "standard",
        Origin::Headless,
    );
    SessionWriter::create(&dir, header).expect("create session")
}

/// 给 step 级事件用的关联 id（run/turn/step/trace 各一个）。
fn ids() -> EventIds {
    EventIds::step(RunId::new(), TurnId::new(), StepId::new(), TraceId::new())
}

/// 追加一条用户消息。
fn append_user(writer: &mut SessionWriter, text: &str) {
    writer
        .append(
            ids(),
            EventKind::UserMessage(MessageData {
                message: Message::user(text, 1_700_000_000_000, MessageSource::User),
            }),
        )
        .expect("append user message");
}

/// 会话日志文件的路径。
fn log_path(data_dir: &Path, id: &str) -> PathBuf {
    sessions_dir(data_dir).join(format!("{id}.jsonl"))
}

// 重命名只追加一条 session.title，写入者来源是 user，日志前缀原样保留。
#[test]
fn rename_appends_a_title_event_without_rewriting_the_log() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path();
    let mut writer = create_session(data_dir);
    let id = writer.session_id().to_string();
    append_user(&mut writer, "first prompt");
    drop(writer);

    let before = load_view(data_dir, &id).expect("view before");
    assert_eq!(before.title.as_deref(), Some("first prompt"));
    let bytes_before = std::fs::read(log_path(data_dir, &id)).expect("read before");
    let events_before = read_session(
        &sessions_dir(data_dir),
        SessionId::parse(&id).expect("parse id"),
    )
    .expect("read session")
    .events
    .len();

    let row = rename_session(data_dir, &id, "  New title  ").expect("rename");
    assert_eq!(row.id, id);
    assert_eq!(row.title.as_deref(), Some("New title"));
    assert_eq!(row.last_seq, before.last_seq + 1);
    assert_eq!(row.message_count, before.messages.len());

    let after = load_view(data_dir, &id).expect("view after");
    assert_eq!(after.title.as_deref(), Some("New title"));
    assert_eq!(after.last_seq, before.last_seq + 1);

    let loaded = read_session(
        &sessions_dir(data_dir),
        SessionId::parse(&id).expect("parse id"),
    )
    .expect("read session");
    assert_eq!(loaded.events.len(), events_before + 1);
    match &loaded.events.last().expect("last event").kind {
        EventKind::SessionTitle(data) => {
            assert_eq!(data.title, "New title");
            assert_eq!(data.source, "user");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // 追加式日志：重命名之后的字节必须以前一份字节为前缀。
    let bytes_after = std::fs::read(log_path(data_dir, &id)).expect("read after");
    assert!(bytes_after.starts_with(&bytes_before));
}

// 标题先 trim 再按字符截断到 60；中日韩字符不会被按字节切坏。
#[test]
fn rename_trims_titles_and_truncates_by_characters() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path();
    let writer = create_session(data_dir);
    let id = writer.session_id().to_string();
    drop(writer);

    let long = "汉".repeat(80);
    let row = rename_session(data_dir, &id, &long).expect("rename long");
    let title = row.title.expect("a recorded title");
    assert_eq!(title, "汉".repeat(60));
    assert_eq!(title.chars().count(), 60);

    let row = rename_session(data_dir, &id, "  spaced out  ").expect("rename spaced");
    assert_eq!(row.title.as_deref(), Some("spaced out"));
}

// 空标题是用法错误，且不会往日志里写任何东西。
#[test]
fn rename_rejects_an_empty_title_and_leaves_the_log_untouched() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path();
    let mut writer = create_session(data_dir);
    let id = writer.session_id().to_string();
    append_user(&mut writer, "keep my title");
    drop(writer);

    let events_before = read_session(
        &sessions_dir(data_dir),
        SessionId::parse(&id).expect("parse id"),
    )
    .expect("read session")
    .events
    .len();

    let err = rename_session(data_dir, &id, " \t\n ").expect_err("empty title");
    match err {
        HeadlessError::BadUsage(message) => {
            assert_eq!(message, "a session title cannot be empty");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let events_after = read_session(
        &sessions_dir(data_dir),
        SessionId::parse(&id).expect("parse id"),
    )
    .expect("read session")
    .events
    .len();
    assert_eq!(events_after, events_before);
    assert_eq!(
        load_view(data_dir, &id).expect("view").title.as_deref(),
        Some("keep my title")
    );
}

// 非法 id、不存在的会话分别在重命名与删除上返回对应错误。
#[test]
fn delete_and_rename_reject_malformed_and_unknown_sessions() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path();
    let writer = create_session(data_dir);
    drop(writer);

    let unknown = SessionId::new().to_string();
    for err in [
        rename_session(data_dir, &unknown, "title").expect_err("rename unknown"),
        delete_session(data_dir, &unknown).expect_err("delete unknown"),
    ] {
        assert!(matches!(err, HeadlessError::UnknownSession(_)), "{err:?}");
    }

    for err in [
        rename_session(data_dir, "not-a-session", "title").expect_err("rename bad id"),
        delete_session(data_dir, "not-a-session").expect_err("delete bad id"),
    ] {
        assert!(matches!(err, HeadlessError::InvalidSessionId(_)), "{err:?}");
    }
}

// 删除后日志文件消失，再读或再删都报未知会话。
#[test]
fn delete_removes_the_log_and_leaves_nothing_to_read() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path();
    let mut writer = create_session(data_dir);
    let id = writer.session_id().to_string();
    append_user(&mut writer, "delete me");
    drop(writer);

    assert!(log_path(data_dir, &id).exists());
    delete_session(data_dir, &id).expect("delete");
    assert!(!log_path(data_dir, &id).exists());

    let err = load_view(data_dir, &id).expect_err("view after delete");
    assert!(matches!(err, HeadlessError::UnknownSession(_)), "{err:?}");
    let err = delete_session(data_dir, &id).expect_err("delete twice");
    assert!(matches!(err, HeadlessError::UnknownSession(_)), "{err:?}");
}

// 写者锁存活期间两个操作都被拒绝；锁释放后重命名恢复正常。
#[test]
fn delete_and_rename_refuse_while_a_writer_holds_the_lock() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path();
    let mut writer = create_session(data_dir);
    let id = writer.session_id().to_string();
    append_user(&mut writer, "locked prompt");

    let err = delete_session(data_dir, &id).expect_err("delete while locked");
    assert!(matches!(err, HeadlessError::SessionBusy(_)), "{err:?}");
    let err = rename_session(data_dir, &id, "too early").expect_err("rename while locked");
    assert!(matches!(err, HeadlessError::SessionBusy(_)), "{err:?}");
    // 被拒绝的两次操作都不能留下痕迹。
    assert_eq!(
        load_view(data_dir, &id).expect("view").title.as_deref(),
        Some("locked prompt")
    );

    drop(writer);
    let row = rename_session(data_dir, &id, "after the lock").expect("rename after unlock");
    assert_eq!(row.title.as_deref(), Some("after the lock"));
}
