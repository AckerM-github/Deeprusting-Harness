//! Session search over real on-disk logs.
//!
//! Every fixture is written with the real [`SessionWriter`] and read back
//! through the real fold, so these tests prove the search projection works on
//! the same bytes the desktop reads.

use std::path::{Path, PathBuf};

use drust_core::{Message, MessageSource, Part, RunId, SessionId, StepId, TraceId, TurnId};
use drust_headless::{search_session, search_sessions, HeadlessError};
use drust_runtime::drust_session::{
    AssistantMessageData, EventIds, EventKind, FinishReason, MessageData, Origin, SessionHeader,
    SessionWriter,
};

/// The sessions directory under a data directory.
fn sessions_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("sessions")
}

/// Create a session log with a fixed creation time and a deterministic preset.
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

/// Correlation ids for a step-scoped event.
fn ids() -> EventIds {
    EventIds::step(RunId::new(), TurnId::new(), StepId::new(), TraceId::new())
}

/// Append one user message whose body is `text`.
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

/// Append one assistant message with the given parts.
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
    // Two occurrences of "hello" in different cases.
    assert_eq!(hit.matches, 2);
    // The snippet keeps the original casing of the stored message.
    assert!(hit.snippet.contains("Hello World"));

    let padded = search_sessions(temp.path(), "  HELLO  ", None).expect("search");
    assert_eq!(padded.query, "HELLO");
    assert_eq!(padded.hits.len(), 1);
}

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
    // Messages keep their transcript order.
    assert!(limited.hits[0].snippet.contains("one"));
    assert!(limited.hits[1].snippet.contains("two"));

    let all = search_sessions(temp.path(), "alpha", None).expect("search");
    assert_eq!(all.hits.len(), 3);
    assert!(!all.truncated);
}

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
    // Newest session first.
    assert_eq!(results.hits[0].session_id, newer_id);
    assert_eq!(results.hits[0].snippet, "alpha newer");
}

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

    // The multi-byte padding on both sides is cut at char boundaries, so the
    // snippet must be exactly the ellipses plus 40 chars, the match, 40 chars.
    assert_eq!(snippet.chars().count(), 1 + 40 + 2 + 40 + 1);
    assert!(snippet.starts_with('…'));
    assert!(snippet.ends_with('…'));
    assert!(snippet.contains("搜索"));
    assert_eq!(snippet.matches('😀').count(), 40);
    assert_eq!(snippet.matches('🚀').count(), 40);
    // A byte slice through a character would show up as a replacement char.
    assert!(!snippet.contains('\u{FFFD}'));
}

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

#[test]
fn unreadable_session_files_are_skipped() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = sessions_dir(temp.path());
    std::fs::create_dir_all(&dir).expect("sessions dir");
    // A parseable id with garbage content, a log with an unparseable name, and
    // a non-log file: one bad file must not hide the readable session.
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

    // Tool-call arguments are not transcript text.
    let args = search_sessions(temp.path(), "secret-args", None).expect("search");
    assert!(args.hits.is_empty());
    assert_eq!(args.sessions_matched, 0);

    // The header (here: the preset) is not searched either.
    let header = search_sessions(temp.path(), "standard", None).expect("search");
    assert!(header.hits.is_empty());
}

#[test]
fn an_empty_data_directory_is_a_clean_empty_result() {
    let temp = tempfile::tempdir().expect("tempdir");
    let results = search_sessions(temp.path(), "anything", None).expect("search");
    assert_eq!(results.query, "anything");
    assert!(results.hits.is_empty());
    assert_eq!(results.sessions_matched, 0);
    assert!(!results.truncated);
}
