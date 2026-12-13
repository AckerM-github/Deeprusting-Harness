//! Reading a session the way a window needs it: a list for the sidebar and a
//! transcript for the pane.
//!
//! Both are projections of the log. Nothing here is stored twice.

use std::path::Path;

use drust_core::SessionId;
use drust_runtime::drust_session::{fold, read_session};
use serde::Serialize;

use crate::error::{HeadlessError, Result};
use crate::stream::UiMessage;

/// One row of the session list, shaped for a UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRow {
    /// Session id.
    pub id: String,
    /// Recorded title, when one exists.
    pub title: Option<String>,
    /// Creation time, epoch milliseconds.
    pub created_at: i64,
    /// Working directory.
    pub cwd: String,
    /// Durable message count.
    pub message_count: usize,
    /// Highest seq.
    pub last_seq: u64,
}

/// A whole session as a pane renders it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionViewDto {
    /// Session id.
    pub id: String,
    /// Recorded title, when one exists.
    pub title: Option<String>,
    /// Working directory the session was created in.
    pub cwd: String,
    /// Creation time, epoch milliseconds.
    pub created_at: i64,
    /// Highest seq.
    pub last_seq: u64,
    /// The transcript, oldest first.
    pub messages: Vec<UiMessage>,
    /// Whole-value projections of the folded session, keyed by projection key.
    pub projections: serde_json::Map<String, serde_json::Value>,
}

/// List sessions, newest first.
pub fn list_rows(data_dir: &Path) -> Result<Vec<SessionRow>> {
    let mut rows: Vec<SessionRow> = crate::session_store::list_sessions(data_dir)?
        .into_iter()
        .map(|summary| SessionRow {
            id: summary.id,
            title: summary.title,
            created_at: summary.created_at,
            cwd: summary.cwd,
            message_count: summary.messages,
            last_seq: summary.last_seq,
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.created_at));
    Ok(rows)
}

/// Read one session and project its transcript.
pub fn load_view(data_dir: &Path, id: &str) -> Result<SessionViewDto> {
    let parsed =
        SessionId::parse(id).map_err(|_| HeadlessError::InvalidSessionId(id.to_string()))?;
    let dir = crate::paths::sessions_dir(data_dir);
    if !dir.join(format!("{parsed}.jsonl")).exists() {
        return Err(HeadlessError::UnknownSession(id.to_string()));
    }
    let loaded = read_session(&dir, parsed)?;
    let folded = fold(&loaded.header, &loaded.events);
    let projections = drust_runtime::ProjectionService::new().project_all(&folded);
    Ok(SessionViewDto {
        id: loaded.header.id.to_string(),
        title: folded
            .state
            .title
            .clone()
            .or_else(|| derive_title(&folded.messages)),
        cwd: loaded.header.cwd.clone(),
        created_at: loaded.header.created_at,
        last_seq: folded.last_seq,
        messages: folded
            .messages
            .iter()
            .map(UiMessage::from_message)
            .collect(),
        projections,
    })
}

/// The title a session shows before one is recorded: the first line of the
/// first thing the user said.
///
/// It is derived, never stored, so the log stays the only fact. Deterministic:
/// the same transcript always yields the same title.
pub fn derive_title(messages: &[drust_core::Message]) -> Option<String> {
    for message in messages {
        if message.role != drust_core::Role::User {
            continue;
        }
        let text = message.text();
        let line = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(unquote)
            .unwrap_or("");
        if line.is_empty() {
            continue;
        }
        let mut title = String::new();
        let mut chars = line.chars().peekable();
        let mut truncated = false;
        for _ in 0..TITLE_CHARS {
            match chars.next() {
                Some(ch) => title.push(if ch.is_whitespace() { ' ' } else { ch }),
                None => break,
            }
        }
        if chars.peek().is_some() {
            truncated = true;
        }
        let title = title.trim().to_string();
        if title.is_empty() {
            return None;
        }
        return Some(if truncated {
            format!("{title}…")
        } else {
            title
        });
    }
    None
}

/// How much of the first line a derived title keeps.
const TITLE_CHARS: usize = 30;

/// Strip the quotes and brackets people wrap a pasted prompt in.
fn unquote(line: &str) -> &str {
    fn is_wrapper(ch: char) -> bool {
        matches!(
            ch,
            '"' | '\'' | '“' | '”' | '‘' | '’' | '「' | '」' | '《' | '》'
        )
    }
    let trimmed = line.trim();
    let start = trimmed
        .find(|ch: char| !is_wrapper(ch))
        .unwrap_or(trimmed.len());
    if start == trimmed.len() {
        return "";
    }
    let rest = &trimmed[start..];
    rest.trim_end_matches(is_wrapper).trim_end()
}
#[cfg(test)]
mod tests {
    use super::{derive_title, load_view};
    use drust_core::{Message, MessageSource};

    fn user(text: &str) -> Message {
        Message::user(text, 1_700_000_000_000, MessageSource::User)
    }

    fn assistant(text: &str) -> Message {
        Message::assistant(
            vec![drust_core::Part::text(text)],
            1_700_000_000_001,
            MessageSource::Model {
                provider: "test".to_string(),
                model: "test".to_string(),
            },
        )
    }

    #[test]
    fn a_session_without_a_title_derives_one_from_the_first_user_line() {
        let messages = vec![
            assistant("hello"),
            user("first line\nsecond line"),
            user("later"),
        ];
        assert_eq!(derive_title(&messages).as_deref(), Some("first line"));
    }

    #[test]
    fn a_long_first_line_is_truncated_deterministically() {
        let long = "x".repeat(40);
        let title = derive_title(&[user(&long)]).expect("a title");
        assert_eq!(title, format!("{}…", "x".repeat(30)));
        assert_eq!(title, derive_title(&[user(&long)]).unwrap());
    }

    #[test]
    fn an_empty_transcript_has_no_title() {
        assert_eq!(derive_title(&[]), None);
        assert_eq!(derive_title(&[user("   \n  ")]), None);
    }

    #[test]
    fn pasted_quotes_are_not_part_of_the_title() {
        let messages = vec![user("\" 解释一下为什么\n第二行")];
        assert_eq!(derive_title(&messages).as_deref(), Some("解释一下为什么"));
    }

    #[test]
    fn load_view_exposes_the_builtin_projections() {
        use crate::paths::sessions_dir;
        use drust_core::{RunId, StepId, TraceId, TurnId};
        use drust_runtime::drust_session::envelope::EventIds;
        use drust_runtime::drust_session::event::{
            DeliverableData, DeliverablePresentedData, EventKind, GoalChangedData, GoalData,
            MessageData, ModelSelectedData, PlanModeData, TitleData, TodoData, TodoWrittenData,
        };
        use drust_runtime::drust_session::header::{Origin, SessionHeader};
        use drust_runtime::drust_session::SessionWriter;

        let temp = tempfile::TempDir::new().expect("temp dir");
        let data_dir = temp.path();
        let dir = sessions_dir(data_dir);
        let header = SessionHeader::new(
            drust_core::SessionId::new(),
            1_700_000_000_000,
            "D:\\Code\\deeprusting",
            "standard",
            Origin::User,
        );
        let id = header.id.to_string();
        let mut writer = SessionWriter::create(&dir, header).expect("writer");

        writer
            .append(
                EventIds::default(),
                EventKind::SessionTitle(TitleData {
                    title: "Recorded title".to_string(),
                    source: "model".to_string(),
                }),
            )
            .expect("title");
        writer
            .append(
                EventIds::default(),
                EventKind::ModelSelected(ModelSelectedData {
                    provider: "openai".to_string(),
                    model: "gpt-5".to_string(),
                }),
            )
            .expect("model");
        writer
            .append(
                EventIds::default(),
                EventKind::TodoWritten(TodoWrittenData {
                    todos: vec![
                        TodoData {
                            content: "write tests".to_string(),
                            status: "completed".to_string(),
                        },
                        TodoData {
                            content: "ship it".to_string(),
                            status: "pending".to_string(),
                        },
                    ],
                }),
            )
            .expect("todos");
        writer
            .append(
                EventIds::default(),
                EventKind::DeliverablePresented(DeliverablePresentedData {
                    files: vec![DeliverableData {
                        path: "out/report.md".to_string(),
                        description: Some("the report".to_string()),
                    }],
                }),
            )
            .expect("deliverable");
        writer
            .append(
                EventIds::default(),
                EventKind::PlanMode(PlanModeData {
                    mode: "plan".to_string(),
                }),
            )
            .expect("plan mode");
        writer
            .append(
                EventIds::default(),
                EventKind::GoalChanged(GoalChangedData {
                    goal: Some(GoalData {
                        goal_id: "goal_0123456789abcdef".to_string(),
                        objective: "finish the task".to_string(),
                        revision: 1,
                        status: "active".to_string(),
                    }),
                    rounds_started: 0,
                }),
            )
            .expect("goal");
        writer
            .append(
                EventIds::step(RunId::new(), TurnId::new(), StepId::new(), TraceId::new()),
                EventKind::UserMessage(MessageData {
                    message: Message::user("hello", 1_700_000_000_001, MessageSource::User),
                }),
            )
            .expect("message");
        drop(writer);

        let view = load_view(data_dir, &id).expect("view");

        assert_eq!(view.title.as_deref(), Some("Recorded title"));
        assert_eq!(view.last_seq, 7);
        assert_eq!(view.messages.len(), 1);
        // 内建的投影集合由 runtime 提供；这里只断言视图覆盖了全部投影，
        // 具体数量随 projection 插件增减而变，不在 headless 侧写死。
        let expected = drust_runtime::ProjectionService::new().keys();
        assert_eq!(view.projections.len(), expected.len());
        assert_eq!(view.projections["tasks"]["tasks"], serde_json::json!([]));
        assert_eq!(
            view.projections["questions"]["pending"],
            serde_json::json!([])
        );

        let todos = &view.projections["todos"];
        assert_eq!(todos["total"], serde_json::json!(2));
        assert_eq!(todos["completed"], serde_json::json!(1));

        let deliverables = &view.projections["deliverables"];
        assert_eq!(
            deliverables["files"][0]["path"],
            serde_json::json!("out/report.md")
        );

        let session = &view.projections["session"];
        assert_eq!(session["provider"], serde_json::json!("openai"));
        assert_eq!(session["title"], serde_json::json!("Recorded title"));
        assert_eq!(session["lastSeq"], serde_json::json!(7));

        let goal = &view.projections["goal"];
        assert_eq!(goal["active"], serde_json::json!(true));
        assert_eq!(goal["status"], serde_json::json!("active"));
        assert_eq!(
            view.projections["planMode"]["mode"],
            serde_json::json!("plan")
        );
        assert_eq!(
            view.projections["planMode"]["planning"],
            serde_json::json!(true)
        );

        let transcript = &view.projections["transcript"];
        assert_eq!(
            transcript["messages"]
                .as_array()
                .map(|messages| messages.len()),
            Some(1)
        );
    }
}
