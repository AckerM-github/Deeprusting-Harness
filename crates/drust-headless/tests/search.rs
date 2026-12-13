//! 会话搜索的集成测试：全部基于真实落盘的日志。
//!
//! 每个 fixture 都用真实的 [`SessionWriter`] 写入、再经真实 fold 读回，因此这里
//! 验证的是桌面端读到的那份字节上的搜索投影，而不是内存里的假数据。

use std::path::{Path, PathBuf};

use drust_core::{Message, MessageSource, Part, RunId, SessionId, StepId, TraceId, TurnId};
use drust_headless::{search_session, search_sessions, HeadlessError};
use drust_runtime::drust_session::{
    AssistantMessageData, EventIds, EventKind, FinishReason, MessageData, Origin, SessionHeader,
    SessionWriter,
};

/// 数据目录下的 sessions 目录。
fn sessions_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("sessions")
}

/// 建一个会话日志：创建时间由调用方指定，preset 固定为 standard，方便断言排序。
fn create_session(data_dir: &Path, created_at: i64) -> SessionWriter {
    let dir = sessions_dir(data_dir);
    let header = SessionHeader::new(
        SessionId::new(),
        created_at,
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

/// 追加一条 assistant 消息，内容由调用方给的 part 组成。
fn append_assistant(writer: &mut SessionWriter, parts: Vec<Part>) {
    writer
        .append(
            ids(),
            EventKind::AssistantMessage(AssistantMessageData {
                message: Message::assistant(
                    parts,
                    1_700_000_001_000,
                    MessageSource::model("test-provider", "test-model"),
                ),
                finish_reason: FinishReason::Stop,
            }),
        )
        .expect("append assistant message");
}

// 命中用户消息时返回唯一一条结果，seq 指向记录它的事件，片段就是原文。
#[test]
fn finds_a_user_message_and_reports_a_snippet() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut writer = create_session(temp.path(), 1_700_000_000_000);
    let session_id = writer.session_id().to_string();
    append_user(&mut writer, "deploy the release");
    drop(writer);

    let results = search_sessions(temp.path(), "deploy", None).expect("search");
    assert_eq!(results.query, "deploy");
    assert_eq!(results.sessions_matched, 1);
    assert!(!results.truncated);
    assert_eq!(results.hits.len(), 1);

    let hit = &results.hits[0];
    assert_eq!(hit.session_id, session_id);
    assert_eq!(hit.role, "user");
    assert_eq!(hit.seq, 1, "the hit points at the event that recorded it");
    assert_eq!(hit.matches, 1);
    assert_eq!(hit.title.as_deref(), Some("deploy the release"));
    assert_eq!(hit.snippet, "deploy the release");
}

// 匹配忽略 ASCII 大小写，但片段保留原文大小写，查询会去首尾空白。
#[test]
fn matching_ignores_ascii_case() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut writer = create_session(temp.path(), 1_700_000_000_000);
    append_user(&mut writer, "Hello World, hello again");
    drop(writer);

    let results = search_sessions(temp.path(), "hELLo", None).expect("search");
    assert_eq!(results.query, "hELLo");
    assert_eq!(results.hits.len(), 1);
    let hit = &results.hits[0];
    // 两处不同大小写的 hello 都要算命中。
    assert_eq!(hit.matches, 2);
    // 片段里保留消息原始的大小写。
    assert!(hit.snippet.contains("Hello World"));

    let padded = search_sessions(temp.path(), "  HELLO  ", None).expect("search");
    assert_eq!(padded.query, "HELLO");
    assert_eq!(padded.hits.len(), 1);
}

// limit 截断命中并置 truncated，被保留的仍按 transcript 顺序。
#[test]
fn the_limit_truncates_and_sets_truncated() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut writer = create_session(temp.path(), 1_700_000_000_000);
    append_user(&mut writer, "alpha one");
    append_user(&mut writer, "alpha two");
    append_user(&mut writer, "alpha three");
    drop(writer);

    let limited = search_sessions(temp.path(), "alpha", Some(2)).expect("search");
    assert_eq!(limited.hits.len(), 2);
    assert!(limited.truncated);
    assert_eq!(limited.sessions_matched, 1);
    // 被保留的命中保持 transcript 顺序。
    assert!(limited.hits[0].snippet.contains("one"));
    assert!(limited.hits[1].snippet.contains("two"));

    let all = search_sessions(temp.path(), "alpha", None).expect("search");
    assert_eq!(all.hits.len(), 3);
    assert!(!all.truncated);
}

// limit 超过 200 时按 200 截断，硬上限不可被调用方突破。
#[test]
fn the_limit_is_capped_at_two_hundred() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut writer = create_session(temp.path(), 1_700_000_000_000);
    let batch: Vec<(EventIds, EventKind)> = (0..250)
        .map(|index| {
            (
                ids(),
                EventKind::UserMessage(MessageData {
                    message: Message::user(
                        format!("cap hit {index}"),
                        1_700_000_000_000,
                        MessageSource::User,
                    ),
                }),
            )
        })
        .collect();
    writer.append_batch(batch).expect("append batch");
    drop(writer);

    let results = search_sessions(temp.path(), "cap hit", Some(1_000)).expect("search");
    assert_eq!(results.hits.len(), 200);
    assert!(results.truncated);
    assert_eq!(results.sessions_matched, 1);
}

// 命中被 limit 截断后仍统计全部命中会话数，排序按会话从新到旧。
#[test]
fn sessions_matched_counts_sessions_even_when_hits_are_truncated() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut older = create_session(temp.path(), 1_700_000_000_000);
    append_user(&mut older, "alpha older");
    drop(older);

    let mut newer = create_session(temp.path(), 1_700_000_100_000);
    let newer_id = newer.session_id().to_string();
    append_user(&mut newer, "alpha newer");
    drop(newer);

    let results = search_sessions(temp.path(), "alpha", Some(1)).expect("search");
    assert_eq!(results.sessions_matched, 2);
    assert_eq!(results.hits.len(), 1);
    assert!(results.truncated);
    // 新会话排在前面。
    assert_eq!(results.hits[0].session_id, newer_id);
    assert_eq!(results.hits[0].snippet, "alpha newer");
}

// 中日韩文字与 emoji 的片段按字符边界切，不产生替换字符。
#[test]
fn cjk_and_emoji_snippets_stay_on_character_boundaries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut writer = create_session(temp.path(), 1_700_000_000_000);
    let text = format!("{}搜索{}", "😀".repeat(50), "🚀".repeat(50));
    append_user(&mut writer, &text);
    drop(writer);

    let results = search_sessions(temp.path(), "搜索", None).expect("search");
    assert_eq!(results.hits.len(), 1);
    let snippet = &results.hits[0].snippet;

    // 两侧多字节填充必须按字符边界裁，片段长度应恰为：省略号 + 40 字符 + 命中
    // + 40 字符 + 省略号。
    assert_eq!(snippet.chars().count(), 1 + 40 + 2 + 40 + 1);
    assert!(snippet.starts_with('…'));
    assert!(snippet.ends_with('…'));
    assert!(snippet.contains("搜索"));
    assert_eq!(snippet.matches('😀').count(), 40);
    assert_eq!(snippet.matches('🚀').count(), 40);
    // 若按字节切穿了字符，这里会出现 U+FFFD 替换字符。
    assert!(!snippet.contains('\u{FFFD}'));
}

// 全空白查询在两个入口都返回 BadUsage，且错误文本固定。
#[test]
fn an_empty_query_is_bad_usage() {
    let temp = tempfile::tempdir().expect("tempdir");
    let err = search_sessions(temp.path(), "   ", None).expect_err("empty query");
    match err {
        HeadlessError::BadUsage(message) => {
            assert_eq!(message, "search needs a non-empty query");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let err = search_session(temp.path(), SessionId::new().as_ref(), "\t", None)
        .expect_err("empty query");
    assert!(matches!(err, HeadlessError::BadUsage(_)));
}

// search_session 只读指定会话：命中、无命中、不存在、非法 id 四种情况。
#[test]
fn search_session_targets_exactly_one_session() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut first = create_session(temp.path(), 1_700_000_000_000);
    let first_id = first.session_id().to_string();
    append_user(&mut first, "alpha in the first session");
    drop(first);

    let mut second = create_session(temp.path(), 1_700_000_100_000);
    append_user(&mut second, "alpha in the second session");
    drop(second);

    let results = search_session(temp.path(), &first_id, "alpha", None).expect("search session");
    assert_eq!(results.sessions_matched, 1);
    assert_eq!(results.hits.len(), 1);
    assert_eq!(results.hits[0].session_id, first_id);
    assert!(results.hits[0].snippet.contains("first"));

    let clean = search_session(temp.path(), &first_id, "missing-term", None).expect("search");
    assert_eq!(clean.sessions_matched, 0);
    assert!(clean.hits.is_empty());
    assert!(!clean.truncated);

    let missing = SessionId::new().to_string();
    let err = search_session(temp.path(), &missing, "alpha", None).expect_err("unknown session");
    assert!(matches!(err, HeadlessError::UnknownSession(_)));

    let err = search_session(temp.path(), "not-a-session", "alpha", None).expect_err("bad id");
    assert!(matches!(err, HeadlessError::InvalidSessionId(_)));
}

// 坏日志、坏文件名、非日志文件都被跳过，好会话照常搜到。
#[test]
fn unreadable_session_files_are_skipped() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = sessions_dir(temp.path());
    std::fs::create_dir_all(&dir).expect("sessions dir");
    // 三种坏文件：id 合法但内容是垃圾、文件名不是合法 id、根本不是日志文件。
    // 它们都不能把那个可读会话藏起来。
    let broken = SessionId::new();
    std::fs::write(
        dir.join(format!("{broken}.jsonl")),
        "{\"not\":\"a session\"}\n",
    )
    .expect("write broken log");
    std::fs::write(dir.join("notasession.jsonl"), "garbage\n").expect("write bad name");
    std::fs::write(dir.join("notes.txt"), "visible answer\n").expect("write notes");

    let mut writer = create_session(temp.path(), 1_700_000_000_000);
    append_user(&mut writer, "alpha survives");
    drop(writer);

    let results = search_sessions(temp.path(), "alpha", None).expect("search");
    assert_eq!(results.sessions_matched, 1);
    assert_eq!(results.hits.len(), 1);
    assert_eq!(results.hits[0].snippet, "alpha survives");

    let none = search_sessions(temp.path(), "visible", None).expect("search");
    assert!(none.hits.is_empty());
    assert_eq!(none.sessions_matched, 0);
}

// 只搜消息文本与推理：工具参数、会话 header 都不算命中。
#[test]
fn only_message_text_and_reasoning_are_searched() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut writer = create_session(temp.path(), 1_700_000_000_000);
    append_assistant(
        &mut writer,
        vec![
            Part::Reasoning {
                text: "hidden-thought about caching".to_string(),
            },
            Part::ToolCall {
                id: "call_1".to_string(),
                name: "grep".to_string(),
                arguments: "{\"pattern\":\"secret-args\"}".to_string(),
            },
            Part::text("visible answer"),
        ],
    );
    drop(writer);

    let reasoning = search_sessions(temp.path(), "hidden-thought", None).expect("search");
    assert_eq!(reasoning.hits.len(), 1);
    assert_eq!(reasoning.hits[0].role, "assistant");
    assert!(reasoning.hits[0].snippet.contains("hidden-thought"));

    // 工具调用参数不属于 transcript 文本，不应命中。
    let args = search_sessions(temp.path(), "secret-args", None).expect("search");
    assert!(args.hits.is_empty());
    assert_eq!(args.sessions_matched, 0);

    // 会话 header（这里是 preset）同样不参与搜索。
    let header = search_sessions(temp.path(), "standard", None).expect("search");
    assert!(header.hits.is_empty());
}

// 数据目录不存在时返回空结果而不是错误。
#[test]
fn an_empty_data_directory_is_a_clean_empty_result() {
    let temp = tempfile::tempdir().expect("tempdir");
    let results = search_sessions(temp.path(), "anything", None).expect("search");
    assert_eq!(results.query, "anything");
    assert!(results.hits.is_empty());
    assert_eq!(results.sessions_matched, 0);
    assert!(!results.truncated);
}
