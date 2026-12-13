//! The projections this crate ships.
//!
//! Each one narrows the folded session to one document a surface renders: the
//! transcript pane, the task panel, the approval dialog, the deliverable list,
//! and the session header line.

use drust_session::SessionView;
use serde::Serialize;
use serde_json::Value;

use crate::wire::WireMessage;
use crate::{to_json, Projection, Registry};

/// Registers every built-in projection on `registry`.
pub(crate) fn register(registry: &mut Registry) {
    registry
        .register(Transcript)
        .register(Todos)
        .register(Tasks)
        .register(Approvals)
        .register(Deliverables)
        .register(Session)
        .register(Goal)
        .register(PlanMode)
        .register(Workspace)
        .register(Questions);
}

/// The rendered message transcript.
pub(crate) struct Transcript;

impl Projection for Transcript {
    fn key(&self) -> &'static str {
        "transcript"
    }

    fn project(&self, view: &SessionView) -> Value {
        #[derive(Serialize)]
        struct Document<'a> {
            messages: Vec<WireMessage<'a>>,
        }

        to_json(&Document {
            messages: view.messages.iter().map(WireMessage::from).collect(),
        })
    }
}

/// The task list written by the model.
pub(crate) struct Todos;

impl Projection for Todos {
    fn key(&self) -> &'static str {
        "todos"
    }

    fn project(&self, view: &SessionView) -> Value {
        #[derive(Serialize)]
        struct Item<'a> {
            content: &'a str,
            status: &'a str,
        }

        #[derive(Serialize)]
        struct Document<'a> {
            items: Vec<Item<'a>>,
            total: usize,
            completed: usize,
        }

        let items: Vec<Item<'_>> = view
            .state
            .todos
            .iter()
            .map(|todo| Item {
                content: todo.content.as_str(),
                status: todo.status.as_str(),
            })
            .collect();
        let total = items.len();
        let completed = items
            .iter()
            .filter(|item| item.status == "completed")
            .count();

        to_json(&Document {
            items,
            total,
            completed,
        })
    }
}

/// The task panel: task states and their handoffs.
pub(crate) struct Tasks;

impl Projection for Tasks {
    fn key(&self) -> &'static str {
        "tasks"
    }

    fn project(&self, view: &SessionView) -> Value {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Handoff<'a> {
            from: &'a str,
            to: &'a str,
            note: Option<&'a str>,
            result: Option<bool>,
            result_detail: Option<&'a str>,
        }

        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Task<'a> {
            task_id: &'a str,
            title: &'a str,
            status: &'a str,
            assignee: Option<&'a str>,
            detail: Option<&'a str>,
            handoffs: Vec<Handoff<'a>>,
        }

        #[derive(Serialize)]
        struct Document<'a> {
            tasks: Vec<Task<'a>>,
        }

        to_json(&Document {
            tasks: view
                .state
                .tasks
                .iter()
                .map(|task| Task {
                    task_id: task.task_id.as_str(),
                    title: task.title.as_str(),
                    status: task.status.as_str(),
                    assignee: task.assignee.as_deref(),
                    detail: task.detail.as_deref(),
                    handoffs: task
                        .handoffs
                        .iter()
                        .map(|handoff| Handoff {
                            from: handoff.from.as_str(),
                            to: handoff.to.as_str(),
                            note: handoff.note.as_deref(),
                            result: handoff.result,
                            result_detail: handoff.result_detail.as_deref(),
                        })
                        .collect(),
                })
                .collect(),
        })
    }
}

/// The approvals that still block the run.
pub(crate) struct Approvals;

impl Projection for Approvals {
    fn key(&self) -> &'static str {
        "approvals"
    }

    fn project(&self, view: &SessionView) -> Value {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Approval<'a> {
            approval_id: &'a str,
            tool_call_id: Option<&'a str>,
            tool_name: Option<&'a str>,
            reason: Option<&'a str>,
        }

        #[derive(Serialize)]
        struct Document<'a> {
            approvals: Vec<Approval<'a>>,
        }

        to_json(&Document {
            approvals: view
                .pending_approvals
                .iter()
                .map(|approval| Approval {
                    approval_id: approval.approval_id.as_str(),
                    tool_call_id: approval.tool_call_id.as_deref(),
                    tool_name: approval.tool_name.as_deref(),
                    reason: approval.reason.as_deref(),
                })
                .collect(),
        })
    }
}

/// The files the model presented.
pub(crate) struct Deliverables;

impl Projection for Deliverables {
    fn key(&self) -> &'static str {
        "deliverables"
    }

    fn project(&self, view: &SessionView) -> Value {
        #[derive(Serialize)]
        struct File<'a> {
            path: &'a str,
            description: Option<&'a str>,
        }

        #[derive(Serialize)]
        struct Document<'a> {
            files: Vec<File<'a>>,
        }

        to_json(&Document {
            files: view
                .state
                .deliverables
                .iter()
                .map(|deliverable| File {
                    path: deliverable.path.as_str(),
                    description: deliverable.description.as_deref(),
                })
                .collect(),
        })
    }
}

/// The session's identity line.
pub(crate) struct Session;

impl Projection for Session {
    fn key(&self) -> &'static str {
        "session"
    }

    fn project(&self, view: &SessionView) -> Value {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Document<'a> {
            title: Option<&'a str>,
            model: Option<&'a str>,
            provider: Option<&'a str>,
            cwd: Option<&'a str>,
            last_seq: u64,
        }

        to_json(&Document {
            title: view.state.title.as_deref(),
            model: view.state.model.as_deref(),
            provider: view.state.provider.as_deref(),
            cwd: view.state.cwd.as_deref(),
            last_seq: view.last_seq,
        })
    }
}
/// The standing goal, if the log ever recorded one.
pub(crate) struct Goal;

impl Projection for Goal {
    fn key(&self) -> &'static str {
        "goal"
    }

    fn project(&self, view: &SessionView) -> Value {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Document<'a> {
            active: bool,
            goal_id: Option<&'a str>,
            objective: Option<&'a str>,
            revision: Option<u64>,
            status: Option<&'a str>,
            rounds_started: Option<u32>,
        }

        let goal = view.state.goal.as_ref();
        to_json(&Document {
            active: goal.is_some(),
            goal_id: goal.map(|goal| goal.goal_id.as_str()),
            objective: goal.map(|goal| goal.objective.as_str()),
            revision: goal.map(|goal| goal.revision),
            status: goal.map(|goal| goal.status.as_str()),
            rounds_started: goal.map(|goal| goal.rounds_started),
        })
    }
}

/// Whether the session is in plan mode.
pub(crate) struct PlanMode;

impl Projection for PlanMode {
    fn key(&self) -> &'static str {
        "planMode"
    }

    fn project(&self, view: &SessionView) -> Value {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Document<'a> {
            mode: Option<&'a str>,
            planning: bool,
        }

        let mode = view.state.plan_mode.as_deref();
        to_json(&Document {
            mode,
            planning: mode == Some("plan"),
        })
    }
}

/// The questions still waiting for an answer.
pub(crate) struct Questions;

/// The working-tree diff the last turn left behind.
pub(crate) struct Workspace;

impl Projection for Workspace {
    fn key(&self) -> &'static str {
        "workspace"
    }

    fn project(&self, view: &SessionView) -> Value {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct File<'a> {
            path: &'a str,
            status: &'a str,
            additions: u64,
            deletions: u64,
        }

        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Document<'a> {
            files: Vec<File<'a>>,
            additions: u64,
            deletions: u64,
        }

        let empty: &[drust_session::fold::WorkspaceFile] = &[];
        let files = view
            .state
            .workspace
            .as_ref()
            .map(|diff| diff.files.as_slice())
            .unwrap_or(empty);
        to_json(&Document {
            files: files
                .iter()
                .map(|file| File {
                    path: &file.path,
                    status: &file.status,
                    additions: file.additions,
                    deletions: file.deletions,
                })
                .collect(),
            additions: files.iter().map(|file| file.additions).sum(),
            deletions: files.iter().map(|file| file.deletions).sum(),
        })
    }
}

impl Projection for Questions {
    fn key(&self) -> &'static str {
        "questions"
    }

    fn project(&self, view: &SessionView) -> Value {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Question<'a> {
            question_id: &'a str,
            question: &'a str,
            options: &'a [String],
            allow_custom: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            tool_call_id: Option<&'a str>,
        }

        #[derive(Serialize)]
        struct Document<'a> {
            pending: Vec<Question<'a>>,
        }

        to_json(&Document {
            pending: view
                .state
                .pending_questions
                .iter()
                .map(|question| Question {
                    question_id: question.question_id.as_str(),
                    question: question.question.as_str(),
                    options: question.options.as_slice(),
                    allow_custom: question.allow_custom,
                    tool_call_id: question.tool_call_id.as_deref(),
                })
                .collect(),
        })
    }
}
