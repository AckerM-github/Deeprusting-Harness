//! Named session projections: whole-value JSON snapshots of a folded log.
//!
//! The session log is the only source of truth and [drust_session::fold] turns
//! it into a [SessionView]. A [Projection] narrows that view to one named
//! document a consumer renders -- a transcript pane, a task panel, an approval
//! dialog -- without learning the event schema. [Registry] is the extension
//! point: a host registers the projections it ships and consumers ask for
//! key -> JSON, so one more state kind no longer means one more DTO field at
//! every layer.

use std::collections::BTreeMap;
use std::sync::Arc;

use drust_session::SessionView;
use serde::Serialize;
use serde_json::{Map, Value};

mod builtin;
mod wire;

/// One named document projected from a folded session.
pub trait Projection: Send + Sync {
    /// Stable key the registry indexes this projection by.
    fn key(&self) -> &'static str;

    /// Wire version of the projected value.
    ///
    /// Consumers may gate migrations on it when the shape changes; the
    /// registry itself does not enforce it.
    fn version(&self) -> u32 {
        1
    }

    /// Project the whole document for one session.
    fn project(&self, view: &SessionView) -> Value;
}

/// The projections a consumer may ask for, indexed by [Projection::key].
///
/// Registration is last-wins: registering an existing key replaces the earlier
/// projection, so a host can override a built-in.
#[derive(Default)]
pub struct Registry {
    projections: BTreeMap<&'static str, Arc<dyn Projection>>,
}

impl Registry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register the given projection, replacing any projection with its key.
    pub fn register(&mut self, projection: impl Projection + 'static) -> &mut Self {
        let projection: Arc<dyn Projection> = Arc::new(projection);
        self.projections.insert(projection.key(), projection);
        self
    }

    /// Registered keys, ascending.
    pub fn keys(&self) -> Vec<&'static str> {
        self.projections.keys().copied().collect()
    }

    /// The projection registered under the given key, when one is.
    pub fn get(&self, key: &str) -> Option<Arc<dyn Projection>> {
        self.projections.get(key).cloned()
    }

    /// Project one document; None when no projection is registered.
    pub fn project(&self, key: &str, view: &SessionView) -> Option<Value> {
        self.get(key).map(|projection| projection.project(view))
    }

    /// Every registered projection as key -> whole value, ascending by key.
    pub fn project_all(&self, view: &SessionView) -> Map<String, Value> {
        self.projections
            .iter()
            .map(|(key, projection)| ((*key).to_owned(), projection.project(view)))
            .collect()
    }
}

/// A registry with every projection this crate ships: approvals, deliverables,
/// goal, planMode, questions, session, tasks, todos, transcript, and workspace.
pub fn builtin() -> Registry {
    let mut registry = Registry::new();
    builtin::register(&mut registry);
    registry
}

/// Serialize one wire struct into the value a projection returns.
///
/// The wire structs are plain data -- no maps with non-string keys, no NaN --
/// so serialization cannot fail; treating a failure as a panic keeps callers
/// free of an error path that cannot happen.
fn to_json<T: Serialize>(item: &T) -> Value {
    serde_json::to_value(item).expect("projection wire shapes are always JSON-serializable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_core::{MediaType, Message, MessageSource, Part};
    use drust_session::fold::{
        Deliverable, PendingApproval, PendingQuestion, SessionState, TaskHandoff, TaskView,
        TodoItem,
    };
    use serde_json::json;

    const CALL_ID: &str = "call_0123456789abcdef";

    fn user_message() -> Message {
        Message::user("hello", 1_700_000_000_000, MessageSource::User)
    }

    fn assistant_message() -> Message {
        Message::assistant(
            vec![
                Part::Reasoning {
                    text: "thinking".to_string(),
                },
                Part::text("hi there"),
                Part::ToolCall {
                    id: CALL_ID.to_string(),
                    name: "read_file".to_string(),
                    arguments: "{\"path\":\"a\"}".to_string(),
                },
                Part::Image {
                    attachment: "sha256:abc".to_string(),
                    media_type: MediaType::Png,
                },
            ],
            1_700_000_000_001,
            MessageSource::model("openai", "gpt-5"),
        )
    }

    fn tool_message() -> Message {
        Message::tool_result(CALL_ID, "done", true, 1_700_000_000_002)
    }

    fn view() -> SessionView {
        SessionView {
            messages: vec![user_message(), assistant_message(), tool_message()],
            state: SessionState {
                provider: Some("openai".to_string()),
                model: Some("gpt-5".to_string()),
                cwd: Some("D:\\Code\\deeprusting".to_string()),
                title: Some("Projection smoke test".to_string()),
                todos: vec![
                    TodoItem {
                        content: "ship".to_string(),
                        status: "completed".to_string(),
                    },
                    TodoItem {
                        content: "test".to_string(),
                        status: "in_progress".to_string(),
                    },
                    TodoItem {
                        content: "review".to_string(),
                        status: "pending".to_string(),
                    },
                ],
                deliverables: vec![
                    Deliverable {
                        path: "out/report.md".to_string(),
                        description: Some("the report".to_string()),
                    },
                    Deliverable {
                        path: "out/plot.png".to_string(),
                        description: None,
                    },
                ],
                tasks: vec![
                    TaskView {
                        task_id: "task_1".to_string(),
                        title: "port the panel".to_string(),
                        status: "completed".to_string(),
                        assignee: Some("agent-b".to_string()),
                        detail: Some("shipped".to_string()),
                        handoffs: vec![TaskHandoff {
                            from: "agent-a".to_string(),
                            to: "agent-b".to_string(),
                            note: Some("take it".to_string()),
                            result: Some(true),
                            result_detail: Some("done".to_string()),
                        }],
                    },
                    TaskView {
                        task_id: "task_2".to_string(),
                        title: "write tests".to_string(),
                        status: "running".to_string(),
                        assignee: None,
                        detail: None,
                        handoffs: Vec::new(),
                    },
                ],
                pending_questions: vec![
                    PendingQuestion {
                        question_id: "qst_0123456789abcdef".to_string(),
                        question: "Which branch should I use?".to_string(),
                        options: vec!["main".to_string(), "release".to_string()],
                        allow_custom: false,
                        tool_call_id: Some(CALL_ID.to_string()),
                    },
                    PendingQuestion {
                        question_id: "qst_fedcba9876543210".to_string(),
                        question: "Which note should I keep?".to_string(),
                        options: Vec::new(),
                        allow_custom: true,
                        tool_call_id: None,
                    },
                ],
                ..SessionState::default()
            },
            pending_approvals: vec![
                PendingApproval {
                    approval_id: "appr_1".to_string(),
                    tool_call_id: Some(CALL_ID.to_string()),
                    tool_name: Some("shell".to_string()),
                    reason: Some("writes files".to_string()),
                },
                PendingApproval {
                    approval_id: "appr_2".to_string(),
                    tool_call_id: None,
                    tool_name: None,
                    reason: None,
                },
            ],
            last_seq: 9,
            last_message_id: None,
            issues: Vec::new(),
        }
    }

    #[test]
    fn builtin_registers_the_documented_keys_in_order() {
        let registry = builtin();
        assert_eq!(
            registry.keys(),
            vec![
                "approvals",
                "deliverables",
                "goal",
                "planMode",
                "questions",
                "session",
                "tasks",
                "todos",
                "transcript",
                "workspace"
            ]
        );
        assert_eq!(
            registry
                .get("transcript")
                .map(|projection| projection.version()),
            Some(1)
        );
        assert!(registry.get("nope").is_none());
        assert!(registry.project("nope", &view()).is_none());
    }

    #[test]
    fn an_empty_registry_projects_nothing() {
        let registry = Registry::new();
        assert!(registry.keys().is_empty());
        assert!(registry.project_all(&SessionView::default()).is_empty());
    }

    #[test]
    fn project_all_returns_every_key_ascending() {
        let all = builtin().project_all(&view());
        let keys: Vec<&str> = all.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "approvals",
                "deliverables",
                "goal",
                "planMode",
                "questions",
                "session",
                "tasks",
                "todos",
                "transcript",
                "workspace"
            ]
        );
    }

    #[test]
    fn transcript_projects_camel_case_parts() {
        let projected = builtin()
            .project("transcript", &view())
            .expect("transcript");
        let messages = projected["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 3);

        let user = &messages[0];
        assert_eq!(user["role"], json!("user"));
        assert_eq!(user["parts"][0]["type"], json!("text"));
        assert_eq!(user["parts"][0]["text"], json!("hello"));
        assert_eq!(user["source"], json!({ "kind": "user" }));
        assert!(
            user.get("content").is_none(),
            "the storage shape must not leak: {user}"
        );

        let assistant = &messages[1];
        assert_eq!(assistant["createdAt"], json!(1_700_000_000_001i64));
        assert_eq!(
            assistant["source"],
            json!({ "kind": "model", "provider": "openai", "model": "gpt-5" })
        );
        let parts = assistant["parts"].as_array().expect("parts");
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0]["type"], json!("reasoning"));
        assert_eq!(parts[1]["type"], json!("text"));
        assert_eq!(parts[2]["type"], json!("toolCall"));
        assert_eq!(parts[2]["id"], json!(CALL_ID));
        assert_eq!(parts[2]["name"], json!("read_file"));
        assert_eq!(parts[3]["type"], json!("image"));
        assert_eq!(parts[3]["mediaType"], json!("image/png"));
        assert!(assistant.get("toolCallId").is_none());
        assert!(assistant.get("isError").is_none());

        let tool = &messages[2];
        assert_eq!(tool["toolCallId"], json!(CALL_ID));
        assert_eq!(tool["isError"], json!(true));
        assert_eq!(tool["source"], json!({ "kind": "tool", "callId": CALL_ID }));
    }

    #[test]
    fn transcript_projects_every_message_source_shape() {
        let messages = vec![
            Message::system("rules", 1),
            Message::assistant(
                vec![Part::text("fixing")],
                2,
                MessageSource::repair("missing tool result"),
            ),
            Message::user(
                "continued",
                3,
                MessageSource::Goal {
                    goal_id: "goal_1".to_string(),
                    revision: 4,
                    round: 2,
                },
            ),
            Message::user(
                "summary",
                4,
                MessageSource::Compaction {
                    compaction_id: "comp_1".to_string(),
                },
            ),
            Message::user(
                "hook",
                5,
                MessageSource::Plugin {
                    plugin: "hooks".to_string(),
                },
            ),
        ];
        let view = SessionView {
            messages,
            ..SessionView::default()
        };

        let projected = builtin().project("transcript", &view).expect("transcript");
        let messages = projected["messages"].as_array().expect("messages array");

        assert_eq!(messages[0]["source"], json!({ "kind": "system" }));
        assert_eq!(
            messages[1]["source"],
            json!({ "kind": "repair", "reason": "missing tool result" })
        );
        assert_eq!(
            messages[2]["source"],
            json!({ "kind": "goal", "goalId": "goal_1", "revision": 4, "round": 2 })
        );
        assert_eq!(
            messages[3]["source"],
            json!({ "kind": "compaction", "compactionId": "comp_1" })
        );
        assert_eq!(
            messages[4]["source"],
            json!({ "kind": "plugin", "plugin": "hooks" })
        );
    }

    #[test]
    fn todos_project_the_list_and_totals() {
        let projected = builtin().project("todos", &view()).expect("todos");
        assert_eq!(projected["total"], json!(3));
        assert_eq!(projected["completed"], json!(1));
        assert_eq!(
            projected["items"],
            json!([
                { "content": "ship", "status": "completed" },
                { "content": "test", "status": "in_progress" },
                { "content": "review", "status": "pending" },
            ])
        );
    }

    #[test]
    fn tasks_project_states_and_handoffs() {
        let projected = builtin().project("tasks", &view()).expect("tasks");
        assert_eq!(
            projected,
            json!({
                "tasks": [
                    {
                        "taskId": "task_1",
                        "title": "port the panel",
                        "status": "completed",
                        "assignee": "agent-b",
                        "detail": "shipped",
                        "handoffs": [
                            {
                                "from": "agent-a",
                                "to": "agent-b",
                                "note": "take it",
                                "result": true,
                                "resultDetail": "done",
                            },
                        ],
                    },
                    {
                        "taskId": "task_2",
                        "title": "write tests",
                        "status": "running",
                        "assignee": null,
                        "detail": null,
                        "handoffs": [],
                    },
                ],
            })
        );
    }

    #[test]
    fn approvals_project_pending_ones_with_camel_case_ids() {
        let projected = builtin().project("approvals", &view()).expect("approvals");
        assert_eq!(
            projected,
            json!({
                "approvals": [
                    {
                        "approvalId": "appr_1",
                        "toolCallId": CALL_ID,
                        "toolName": "shell",
                        "reason": "writes files",
                    },
                    {
                        "approvalId": "appr_2",
                        "toolCallId": null,
                        "toolName": null,
                        "reason": null,
                    },
                ],
            })
        );
    }

    #[test]
    fn questions_project_pending_ones_with_camel_case_ids() {
        let projected = builtin().project("questions", &view()).expect("questions");
        assert_eq!(
            projected,
            json!({
                "pending": [
                    {
                        "questionId": "qst_0123456789abcdef",
                        "question": "Which branch should I use?",
                        "options": ["main", "release"],
                        "allowCustom": false,
                        "toolCallId": CALL_ID,
                    },
                    {
                        "questionId": "qst_fedcba9876543210",
                        "question": "Which note should I keep?",
                        "options": [],
                        "allowCustom": true,
                    },
                ],
            })
        );
    }

    #[test]
    fn deliverables_project_presented_files() {
        let projected = builtin()
            .project("deliverables", &view())
            .expect("deliverables");
        assert_eq!(
            projected,
            json!({
                "files": [
                    { "path": "out/report.md", "description": "the report" },
                    { "path": "out/plot.png", "description": null },
                ],
            })
        );
    }

    #[test]
    fn session_projects_identity_and_last_seq() {
        let projected = builtin().project("session", &view()).expect("session");
        assert_eq!(
            projected,
            json!({
                "title": "Projection smoke test",
                "model": "gpt-5",
                "provider": "openai",
                "cwd": "D:\\Code\\deeprusting",
                "lastSeq": 9,
            })
        );
    }

    #[test]
    fn an_empty_view_projects_empty_documents() {
        let all = builtin().project_all(&SessionView::default());
        assert_eq!(all["transcript"], json!({ "messages": [] }));
        assert_eq!(
            all["todos"],
            json!({ "items": [], "total": 0, "completed": 0 })
        );
        assert_eq!(all["approvals"], json!({ "approvals": [] }));
        assert_eq!(all["deliverables"], json!({ "files": [] }));
        assert_eq!(all["tasks"], json!({ "tasks": [] }));
        assert_eq!(all["questions"], json!({ "pending": [] }));
        assert_eq!(
            all["session"],
            json!({ "title": null, "model": null, "provider": null, "cwd": null, "lastSeq": 0 })
        );
    }

    struct Marker;

    impl Projection for Marker {
        fn key(&self) -> &'static str {
            "todos"
        }

        fn version(&self) -> u32 {
            2
        }

        fn project(&self, _view: &SessionView) -> Value {
            json!({ "overridden": true })
        }
    }

    #[test]
    fn goal_and_plan_mode_report_their_absence_without_a_null_document() {
        let registry = builtin();
        let goal = registry.project("goal", &view()).expect("goal");
        assert_eq!(goal["active"], json!(false));
        assert!(goal["objective"].is_null(), "{goal}");
        let plan = registry.project("planMode", &view()).expect("planMode");
        assert_eq!(plan["planning"], json!(false));
        assert!(plan["mode"].is_null(), "{plan}");
    }

    #[test]
    fn workspace_projects_the_diff_and_its_totals() {
        let mut view = view();
        view.state.workspace = Some(drust_session::WorkspaceDiff {
            files: vec![
                drust_session::WorkspaceFile {
                    path: "src/lib.rs".to_owned(),
                    status: "modified".to_owned(),
                    additions: 4,
                    deletions: 2,
                },
                drust_session::WorkspaceFile {
                    path: "notes.md".to_owned(),
                    status: "added".to_owned(),
                    additions: 3,
                    deletions: 0,
                },
            ],
        });
        let projected = builtin().project("workspace", &view).expect("workspace");
        assert_eq!(projected["additions"], json!(7));
        assert_eq!(projected["deletions"], json!(2));
        assert_eq!(projected["files"][0]["path"], json!("src/lib.rs"));
        assert_eq!(projected["files"][0]["status"], json!("modified"));
        assert_eq!(projected["files"][1]["additions"], json!(3));
    }

    #[test]
    fn workspace_without_a_diff_projects_an_empty_list() {
        let projected = builtin().project("workspace", &view()).expect("workspace");
        assert_eq!(projected["files"], json!([]));
        assert_eq!(projected["additions"], json!(0));
    }

    #[test]
    fn a_host_can_override_a_builtin_by_registering_the_same_key() {
        let mut registry = builtin();
        assert_eq!(
            registry.get("todos").map(|projection| projection.version()),
            Some(1)
        );

        registry.register(Marker);

        assert_eq!(registry.keys().len(), 10);
        assert_eq!(
            registry.get("todos").map(|projection| projection.version()),
            Some(2)
        );
        assert_eq!(
            registry.project("todos", &view()),
            Some(json!({ "overridden": true }))
        );
    }
}
