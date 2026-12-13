//! Fold: a pure projection of the log into everything downstream needs.
//!
//! The fold reads events and produces the message list a model sees and the
//! state a UI renders. It never touches the clock, the filesystem, or the
//! network, so replaying the same log always yields the same view.

use std::collections::{BTreeMap, BTreeSet};

use drust_core::{Message, MessageId, Part, Role, TurnId};

use crate::envelope::Event;
use crate::event::{
    CompactionDoneData, EventKind, TaskHandoffData, TaskHandoffResultData, TaskStateData,
    TurnReason,
};
use crate::header::SessionHeader;

/// A todo item, as recorded by `todo.written`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    /// Item text.
    pub content: String,
    /// One of pending / in_progress / completed.
    pub status: String,
}

/// A file the agent handed to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deliverable {
    /// Path relative to the session cwd, or absolute.
    pub path: String,
    /// Optional caption.
    pub description: Option<String>,
}

/// The run goal, as recorded by `goal.changed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalState {
    /// Stable goal id the log assigns.
    pub goal_id: String,
    /// The objective text shown to the user.
    pub objective: String,
    /// Revision the goal had when the state was recorded.
    pub revision: u64,
    /// One of active / paused / done.
    pub status: String,
    /// Model rounds this goal has started so far.
    pub rounds_started: u32,
}

/// One handoff recorded on a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskHandoff {
    /// Who gave the task up.
    pub from: String,
    /// Who took it over.
    pub to: String,
    /// Optional context passed along with the handoff.
    pub note: Option<String>,
    /// Whether the receiver accepted it; `None` until a result is recorded.
    pub result: Option<bool>,
    /// Optional reason or outcome detail from the result event.
    pub result_detail: Option<String>,
}

/// A task as recorded by `task.state` and its handoffs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskView {
    /// Stable task id the log assigns.
    pub task_id: String,
    /// Human-facing task title.
    pub title: String,
    /// One of pending / running / completed / failed / cancelled.
    pub status: String,
    /// Who currently owns the task.
    pub assignee: Option<String>,
    /// Free-form progress detail.
    pub detail: Option<String>,
    /// Handoffs in the order they were recorded.
    pub handoffs: Vec<TaskHandoff>,
}

/// Session-wide state accumulated from state events.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionState {
    /// Provider serving the session.
    pub provider: Option<String>,
    /// Model serving the session.
    pub model: Option<String>,
    /// Working directory the tools resolve against.
    pub cwd: Option<String>,
    /// Human-facing session title.
    pub title: Option<String>,
    /// Current todo list.
    pub todos: Vec<TodoItem>,
    /// Files presented to the user.
    pub deliverables: Vec<Deliverable>,
    /// Task panel entries, in the order their first state event appeared.
    pub tasks: Vec<TaskView>,
    /// Active plan mode, when the log turned it on.
    pub plan_mode: Option<String>,
    /// Current run goal, when one was set.
    pub goal: Option<GoalState>,
    /// Questions the log shows as asked but not answered, in ask order.
    pub pending_questions: Vec<PendingQuestion>,
    /// Files the last turn changed, as git reported them.
    pub workspace: Option<WorkspaceDiff>,
}

/// The working-tree diff one turn left behind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceDiff {
    /// Files, in the order git listed them.
    pub files: Vec<WorkspaceFile>,
}

/// One changed file inside [WorkspaceDiff].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceFile {
    /// Path relative to the repository root.
    pub path: String,
    /// One of added / modified / deleted / renamed / untracked.
    pub status: String,
    /// Lines added.
    pub additions: u64,
    /// Lines removed.
    pub deletions: u64,
}

/// An approval the log shows as requested but not decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    /// Approval id a decision will reference.
    pub approval_id: String,
    /// Call waiting for the decision.
    pub tool_call_id: Option<String>,
    /// Tool name.
    pub tool_name: Option<String>,
    /// Why approval was requested.
    pub reason: Option<String>,
}

/// A question the log shows as asked but not answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingQuestion {
    /// Question id an answer will reference.
    pub question_id: String,
    /// The question shown to the user.
    pub question: String,
    /// Options a user may pick from; empty means free-form only.
    pub options: Vec<String>,
    /// Whether a free-form answer is accepted in addition to the options.
    pub allow_custom: bool,
    /// Call that asked the question, when a tool asked it.
    pub tool_call_id: Option<String>,
}

/// Something the fold noticed but could recover from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldIssue {
    /// Seq of the event that caused it, when known.
    pub seq: u64,
    /// What is wrong.
    pub detail: String,
}

/// Everything derived from one log.
#[derive(Debug, Clone, Default)]
pub struct SessionView {
    /// Messages in order, including fold-derived repairs.
    pub messages: Vec<Message>,
    /// Accumulated state.
    pub state: SessionState,
    /// Approvals still waiting for an answer.
    pub pending_approvals: Vec<PendingApproval>,
    /// Highest seq seen.
    pub last_seq: u64,
    /// Most recently recorded message.
    pub last_message_id: Option<MessageId>,
    /// Recoverable anomalies noticed while folding.
    pub issues: Vec<FoldIssue>,
}

impl SessionView {
    /// Text of the last assistant message, if any.
    pub fn last_assistant_text(&self) -> Option<String> {
        self.messages
            .iter()
            .rev()
            .find(|message| message.role == Role::Assistant)
            .map(|message| message.text())
    }
}

struct TurnFacts {
    reason: Option<TurnReason>,
}

/// Project a log into a view.
pub fn fold(header: &SessionHeader, events: &[Event]) -> SessionView {
    let mut view = SessionView {
        state: SessionState {
            cwd: Some(header.cwd.clone()),
            ..SessionState::default()
        },
        ..SessionView::default()
    };
    // turn id -> what ended it, plus the turn each message belongs to.
    let mut turns: BTreeMap<TurnId, TurnFacts> = BTreeMap::new();
    let mut message_turn: Vec<Option<TurnId>> = Vec::new();
    let mut current_turn: Option<TurnId> = None;
    let mut pending: BTreeMap<String, PendingApproval> = BTreeMap::new();

    for event in events {
        view.last_seq = view.last_seq.max(event.seq);
        match &event.kind {
            EventKind::TurnStarted(_) => {
                current_turn = event.ids.turn_id.clone();
                if let Some(turn) = current_turn.clone() {
                    turns.entry(turn).or_insert(TurnFacts { reason: None });
                }
            }
            EventKind::TurnEnded(data) => {
                if let Some(turn) = current_turn.clone().or_else(|| event.ids.turn_id.clone()) {
                    turns.insert(
                        turn,
                        TurnFacts {
                            reason: Some(data.reason.clone()),
                        },
                    );
                }
                current_turn = None;
            }
            EventKind::UserMessage(data)
            | EventKind::SystemMessage(data)
            | EventKind::DeveloperMessage(data) => {
                push_message(&mut view, &mut message_turn, &data.message, event);
            }
            EventKind::AssistantMessage(data) => {
                push_message(&mut view, &mut message_turn, &data.message, event);
            }
            EventKind::ToolResult(data) => {
                push_message(&mut view, &mut message_turn, &data.message, event);
            }
            EventKind::ModelSelected(data) => {
                view.state.provider = Some(data.provider.clone());
                view.state.model = Some(data.model.clone());
            }
            EventKind::CwdChanged(data) => {
                view.state.cwd = Some(data.cwd.clone());
            }
            EventKind::ApprovalRequested(data) => {
                pending.insert(
                    data.approval_id.clone(),
                    PendingApproval {
                        approval_id: data.approval_id.clone(),
                        tool_call_id: Some(data.tool_call_id.as_str().to_string()),
                        tool_name: Some(data.tool_name.clone()),
                        reason: data.reason.clone(),
                    },
                );
            }
            EventKind::ApprovalDecided(data) => {
                pending.remove(&data.approval_id);
            }
            EventKind::QuestionRequested(data) => {
                // The same question can be requested twice after a replay or a
                // retried call; the first request wins.
                let known = view
                    .state
                    .pending_questions
                    .iter()
                    .any(|question| question.question_id == data.question_id);
                if !known {
                    view.state.pending_questions.push(PendingQuestion {
                        question_id: data.question_id.clone(),
                        question: data.question.clone(),
                        options: data.options.clone(),
                        allow_custom: data.allow_custom,
                        tool_call_id: data
                            .tool_call_id
                            .as_ref()
                            .map(|call| call.as_str().to_string()),
                    });
                }
            }
            EventKind::QuestionAnswered(data) => {
                let before = view.state.pending_questions.len();
                view.state
                    .pending_questions
                    .retain(|question| question.question_id != data.question_id);
                if view.state.pending_questions.len() == before {
                    view.issues.push(FoldIssue {
                        seq: event.seq,
                        detail: format!(
                            "question.answered references unknown question {}",
                            data.question_id
                        ),
                    });
                }
            }
            EventKind::MessageReplaced(data) => {
                replace_message(&mut view, event, &data.message_id, &data.message);
            }
            EventKind::CompactionDone(data) => {
                apply_compaction(&mut view, &mut message_turn, event, data);
            }
            EventKind::SessionTitle(data) => view.state.title = Some(data.title.clone()),
            EventKind::TodoWritten(data) => {
                view.state.todos = data
                    .todos
                    .iter()
                    .map(|todo| TodoItem {
                        content: todo.content.clone(),
                        status: todo.status.clone(),
                    })
                    .collect();
            }
            EventKind::DeliverablePresented(data) => {
                view.state.deliverables = data
                    .files
                    .iter()
                    .map(|file| Deliverable {
                        path: file.path.clone(),
                        description: file.description.clone(),
                    })
                    .collect();
            }
            EventKind::TaskState(data) => {
                if !TASK_STATUSES.contains(&data.status.as_str()) {
                    view.issues.push(FoldIssue {
                        seq: event.seq,
                        detail: format!(
                            "task.state for task {} has unknown status {:?}",
                            data.task_id, data.status
                        ),
                    });
                }
                upsert_task(&mut view.state.tasks, data);
            }
            EventKind::TaskHandoff(data) => apply_handoff(&mut view, event, data),
            EventKind::TaskHandoffResult(data) => apply_handoff_result(&mut view, event, data),
            EventKind::GoalChanged(data) => {
                view.state.goal = data.goal.as_ref().map(|goal| GoalState {
                    goal_id: goal.goal_id.clone(),
                    objective: goal.objective.clone(),
                    revision: goal.revision,
                    status: goal.status.clone(),
                    rounds_started: data.rounds_started,
                });
            }
            EventKind::PlanMode(data) => {
                view.state.plan_mode = Some(data.mode.clone());
            }
            EventKind::WorkspaceChanged(data) => {
                view.state.workspace = Some(WorkspaceDiff {
                    files: data
                        .files
                        .iter()
                        .map(|file| WorkspaceFile {
                            path: file.path.clone(),
                            status: file.status.clone(),
                            additions: file.additions,
                            deletions: file.deletions,
                        })
                        .collect(),
                });
            }
            EventKind::RunStarted(_)
            | EventKind::RunCheckpoint(_)
            | EventKind::RunFinished(_)
            | EventKind::StepStarted(_)
            | EventKind::StepEnded(_)
            | EventKind::ToolCall(_)
            | EventKind::HookDenied(_)
            | EventKind::PresetSelected(_)
            | EventKind::PermissionPolicy(_)
            | EventKind::SandboxMode(_)
            | EventKind::ScheduleFired(_)
            | EventKind::McpServer(_) => {}
            // A fork marker only describes lineage; it changes no projected state.
            EventKind::SessionForked(_) => {}
        }
    }

    view.pending_approvals = pending.into_values().collect();
    repair_tool_pairs(&mut view, &message_turn, &turns);
    view
}

fn push_message(
    view: &mut SessionView,
    message_turn: &mut Vec<Option<TurnId>>,
    message: &Message,
    event: &Event,
) {
    view.messages.push(message.clone());
    view.last_message_id = Some(message.id.clone());
    message_turn.push(event.ids.turn_id.clone());
}

fn replace_message(view: &mut SessionView, event: &Event, id: &MessageId, message: &Message) {
    if let Some(slot) = view.messages.iter_mut().find(|existing| existing.id == *id) {
        slot.content = message.content.clone();
        slot.is_error = message.is_error;
        view.last_message_id = Some(id.clone());
    } else {
        view.issues.push(FoldIssue {
            seq: event.seq,
            detail: format!("message.replaced references unknown message {id}"),
        });
    }
}

/// Statuses a `task.state` event may carry.
const TASK_STATUSES: [&str; 5] = ["pending", "running", "completed", "failed", "cancelled"];

/// Apply a `task.state`: update the existing task in place or append a new one.
///
/// Updating keeps the handoff history, so a state change never erases it.
fn upsert_task(tasks: &mut Vec<TaskView>, data: &TaskStateData) {
    match tasks.iter_mut().find(|task| task.task_id == data.task_id) {
        Some(task) => {
            task.title = data.title.clone();
            task.status = data.status.clone();
            task.assignee = data.assignee.clone();
            task.detail = data.detail.clone();
        }
        None => tasks.push(TaskView {
            task_id: data.task_id.clone(),
            title: data.title.clone(),
            status: data.status.clone(),
            assignee: data.assignee.clone(),
            detail: data.detail.clone(),
            handoffs: Vec::new(),
        }),
    }
}

/// Apply a `task.handoff`: append it to the task, creating a placeholder when
/// the state event has not been seen yet.
fn apply_handoff(view: &mut SessionView, event: &Event, data: &TaskHandoffData) {
    let handoff = TaskHandoff {
        from: data.from.clone(),
        to: data.to.clone(),
        note: data.note.clone(),
        result: None,
        result_detail: None,
    };
    match view
        .state
        .tasks
        .iter_mut()
        .find(|task| task.task_id == data.task_id)
    {
        Some(task) => task.handoffs.push(handoff),
        None => {
            let task_id = data.task_id.clone();
            view.state.tasks.push(TaskView {
                task_id: task_id.clone(),
                title: String::new(),
                status: "pending".to_string(),
                assignee: None,
                detail: None,
                handoffs: vec![handoff],
            });
            view.issues.push(FoldIssue {
                seq: event.seq,
                detail: format!("task.handoff references unknown task {task_id}"),
            });
        }
    }
}

/// Apply a `task.handoff.result`: fill the most recent open handoff for the
/// same pair of agents.
fn apply_handoff_result(view: &mut SessionView, event: &Event, data: &TaskHandoffResultData) {
    let matched = view
        .state
        .tasks
        .iter_mut()
        .find(|task| task.task_id == data.task_id)
        .and_then(|task| {
            task.handoffs.iter_mut().rev().find(|handoff| {
                handoff.from == data.from && handoff.to == data.to && handoff.result.is_none()
            })
        });
    match matched {
        Some(handoff) => {
            handoff.result = Some(data.ok);
            handoff.result_detail = data.detail.clone();
        }
        None => view.issues.push(FoldIssue {
            seq: event.seq,
            detail: format!(
                "task.handoff.result for task {} matches no open {} -> {} handoff",
                data.task_id, data.from, data.to
            ),
        }),
    }
}

/// Apply a `compaction.done` event: the summary stands where its block stood.
///
/// The covered messages are removed in place and the summary is inserted at the
/// first removed position, so everything before and after keeps its order. A
/// `covers` list that names no usable contiguous block is recorded as an issue
/// and the summary is appended instead; the log stays authoritative and the view
/// stays recoverable.
fn apply_compaction(
    view: &mut SessionView,
    message_turn: &mut Vec<Option<TurnId>>,
    event: &Event,
    data: &CompactionDoneData,
) {
    match compaction_span(&view.messages, &data.covers) {
        Ok((start, end)) => {
            view.messages
                .splice(start..end, std::iter::once(data.message.clone()));
            message_turn.splice(start..end, std::iter::once(event.ids.turn_id.clone()));
            // Only a summary that now sits at the tail is the last durable message.
            if start + 1 == view.messages.len() {
                view.last_message_id = Some(data.message.id.clone());
            }
        }
        Err(detail) => {
            view.issues.push(FoldIssue {
                seq: event.seq,
                detail,
            });
            view.messages.push(data.message.clone());
            view.last_message_id = Some(data.message.id.clone());
            message_turn.push(event.ids.turn_id.clone());
        }
    }
}

/// Locate the contiguous block a `covers` list names, as a half-open range.
///
/// Fails with an English reason when the list is empty, repeats a message, names
/// a message the view does not hold, or names messages that are not adjacent.
fn compaction_span(messages: &[Message], covers: &[MessageId]) -> Result<(usize, usize), String> {
    if covers.is_empty() {
        return Err("compaction.done has an empty covers list".to_string());
    }
    let mut seen: BTreeSet<&MessageId> = BTreeSet::new();
    let mut indices = Vec::with_capacity(covers.len());
    for id in covers {
        if !seen.insert(id) {
            return Err(format!(
                "compaction.done covers message {id} more than once"
            ));
        }
        match messages.iter().position(|message| &message.id == id) {
            Some(index) => indices.push(index),
            None => {
                return Err(format!(
                    "compaction.done covers message {id}, which is not in the view"
                ))
            }
        }
    }
    indices.sort_unstable();
    let start = indices[0];
    let end = start + indices.len();
    if indices[indices.len() - 1] != end - 1 {
        return Err(format!(
            "compaction.done covers messages that are not contiguous in the view (indices {indices:?})"
        ));
    }
    Ok((start, end))
}

/// Add the derived result for calls a stopped turn never answered.
fn repair_tool_pairs(
    view: &mut SessionView,
    message_turn: &[Option<TurnId>],
    turns: &BTreeMap<TurnId, TurnFacts>,
) {
    let mut out: Vec<Message> = Vec::with_capacity(view.messages.len());
    let mut index = 0;

    while index < view.messages.len() {
        let message = &view.messages[index];
        let calls: Vec<String> = message
            .content
            .iter()
            .filter_map(|part| match part {
                Part::ToolCall { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();

        out.push(message.clone());
        index += 1;
        if calls.is_empty() {
            continue;
        }

        // Absorb the results that follow, then derive the ones that never came.
        let mut answered: Vec<String> = Vec::new();
        while index < view.messages.len() {
            let candidate = &view.messages[index];
            if candidate.role != Role::Tool {
                break;
            }
            let call_id = candidate.tool_call_id.clone().unwrap_or_default();
            if !calls.contains(&call_id) {
                break;
            }
            answered.push(call_id);
            out.push(candidate.clone());
            index += 1;
        }

        let turn = message_turn.get(index.saturating_sub(1)).cloned().flatten();
        let stopped = turn
            .and_then(|turn| turns.get(&turn))
            .and_then(|facts| facts.reason.clone())
            .map(|reason| !matches!(reason, TurnReason::Completed));

        for call_id in calls.iter().filter(|id| !answered.contains(id)) {
            match drust_core::CallId::parse(call_id) {
                Ok(call) => {
                    if stopped == Some(true) {
                        out.push(Message::repair_missing_result(&call, message.created_at));
                    } else {
                        view.issues.push(FoldIssue {
                            seq: view.last_seq,
                            detail: format!(
                                "tool call {call_id} has no result and its turn did not stop"
                            ),
                        });
                        out.push(Message::repair_missing_result(&call, message.created_at));
                    }
                }
                Err(err) => view.issues.push(FoldIssue {
                    seq: view.last_seq,
                    detail: format!("tool call id {call_id} is invalid: {err}"),
                }),
            }
        }
    }

    view.messages = out;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::EventIds;
    use crate::event::{
        AssistantMessageData, FinishReason, GoalChangedData, GoalData, MessageData, PlanModeData,
        QuestionAnsweredBy, QuestionAnsweredData, QuestionRequestedData, TurnEndedData,
        WorkspaceChangedData, WorkspaceFileData,
    };
    use crate::event::{HookDeniedData, ToolCallData, ToolResultData};
    use crate::header::{Origin, SessionHeader};
    use drust_core::{CallId, MessageSource, RunId, StepId, TraceId};

    fn header() -> SessionHeader {
        SessionHeader::new(
            drust_core::SessionId::new(),
            1_700_000_000_000,
            "D:\\Code\\deeprusting",
            "standard",
            Origin::User,
        )
    }

    struct Ctx {
        run: RunId,
        turn: TurnId,
        step: StepId,
        trace: TraceId,
    }

    impl Ctx {
        fn new() -> Self {
            Self {
                run: RunId::new(),
                turn: TurnId::new(),
                step: StepId::new(),
                trace: TraceId::new(),
            }
        }
        fn ids(&self) -> EventIds {
            EventIds::step(
                self.run.clone(),
                self.turn.clone(),
                self.step.clone(),
                self.trace.clone(),
            )
        }
    }

    fn user_event(seq: u64, ts: i64, ctx: &Ctx, message: &Message) -> Event {
        Event::new(
            seq,
            ts,
            ctx.ids(),
            EventKind::UserMessage(MessageData {
                message: message.clone(),
            }),
        )
    }

    fn summary(text: &str, ts: i64, compaction_id: &str) -> Message {
        Message::user(
            text,
            ts,
            MessageSource::Compaction {
                compaction_id: compaction_id.to_string(),
            },
        )
    }

    fn compaction_event(
        seq: u64,
        ts: i64,
        ctx: &Ctx,
        compaction_id: &str,
        covers: &[MessageId],
        message: Message,
    ) -> Event {
        Event::new(
            seq,
            ts,
            ctx.ids(),
            EventKind::CompactionDone(CompactionDoneData {
                compaction_id: compaction_id.to_string(),
                covers: covers.to_vec(),
                message,
            }),
        )
    }

    #[test]
    fn simple_exchange_folds_in_order() {
        let ctx = Ctx::new();
        let header = header();
        let mut events = Vec::new();
        let seq = |n: u64| n;
        events.push(Event::new(
            seq(1),
            10,
            ctx.ids(),
            EventKind::TurnStarted(crate::event::Empty {}),
        ));
        events.push(Event::new(
            seq(2),
            10,
            ctx.ids(),
            EventKind::UserMessage(MessageData {
                message: Message::user("hi", 10, MessageSource::User),
            }),
        ));
        events.push(Event::new(
            seq(3),
            11,
            ctx.ids(),
            EventKind::AssistantMessage(AssistantMessageData {
                message: Message::assistant(
                    vec![Part::text("hello")],
                    11,
                    MessageSource::model("p", "m"),
                ),
                finish_reason: FinishReason::Stop,
            }),
        ));
        events.push(Event::new(
            seq(4),
            12,
            ctx.ids(),
            EventKind::TurnEnded(TurnEndedData {
                reason: TurnReason::Completed,
            }),
        ));

        let view = fold(&header, &events);
        assert_eq!(view.messages.len(), 2);
        assert_eq!(view.messages[0].text(), "hi");
        assert_eq!(view.messages[1].text(), "hello");
        assert_eq!(view.last_seq, 4);
        assert_eq!(view.state.cwd.as_deref(), Some("D:\\Code\\deeprusting"));
        assert!(view.issues.is_empty());
        assert!(view.pending_approvals.is_empty());
    }

    #[test]
    fn unanswered_call_in_aborted_turn_becomes_a_repair() {
        let ctx = Ctx::new();
        let header = header();
        let call = CallId::new();
        let assistant = Message {
            role: Role::Assistant,
            content: vec![Part::ToolCall {
                id: call.as_str().to_string(),
                name: "read_file".to_string(),
                arguments: "{}".to_string(),
            }],
            ..Message::assistant(Vec::new(), 20, MessageSource::model("p", "m"))
        };

        let events = vec![
            Event::new(
                1,
                20,
                ctx.ids(),
                EventKind::TurnStarted(crate::event::Empty {}),
            ),
            Event::new(
                2,
                20,
                ctx.ids(),
                EventKind::AssistantMessage(AssistantMessageData {
                    message: assistant,
                    finish_reason: FinishReason::ToolCalls,
                }),
            ),
            Event::new(
                3,
                21,
                ctx.ids(),
                EventKind::TurnEnded(TurnEndedData {
                    reason: TurnReason::Aborted {
                        by: crate::event::AbortBy::User,
                        message: None,
                    },
                }),
            ),
        ];

        let view = fold(&header, &events);
        assert_eq!(view.messages.len(), 2);
        let repair = &view.messages[1];
        assert_eq!(repair.role, Role::Tool);
        assert!(repair.is_error);
        assert_eq!(repair.tool_call_id.as_deref(), Some(call.as_str()));
        assert!(repair.id.is_repair());
    }

    #[test]
    fn replacement_mutates_in_place() {
        let ctx = Ctx::new();
        let header = header();
        let message = Message::user("original", 30, MessageSource::User);
        let id = message.id.clone();
        let events = vec![
            Event::new(
                1,
                30,
                ctx.ids(),
                EventKind::UserMessage(MessageData {
                    message: message.clone(),
                }),
            ),
            Event::new(
                2,
                31,
                ctx.ids(),
                EventKind::MessageReplaced(crate::event::MessageReplacedData {
                    message_id: id.clone(),
                    message: Message {
                        content: vec![Part::text("edited")],
                        ..message
                    },
                }),
            ),
        ];

        let view = fold(&header, &events);
        assert_eq!(view.messages.len(), 1);
        assert_eq!(view.messages[0].text(), "edited");
        assert_eq!(view.last_message_id.as_ref(), Some(&id));
    }

    #[test]
    fn compaction_replaces_the_covered_block_in_place() {
        let ctx = Ctx::new();
        let header = header();
        let first = Message::user("first", 40, MessageSource::User);
        let second = Message::user("second", 41, MessageSource::User);
        let third = Message::user("third", 42, MessageSource::User);
        let events = vec![
            user_event(1, 40, &ctx, &first),
            user_event(2, 41, &ctx, &second),
            user_event(3, 42, &ctx, &third),
            compaction_event(
                4,
                43,
                &ctx,
                "cmp_0123456789abcdef",
                &[first.id.clone(), second.id.clone()],
                summary("summary", 43, "cmp_0123456789abcdef"),
            ),
        ];

        let view = fold(&header, &events);
        assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
        assert_eq!(view.messages.len(), 2);
        assert_eq!(view.messages[0].text(), "summary");
        assert_eq!(view.messages[1].text(), "third");
        assert!(matches!(
            view.messages[0].source,
            MessageSource::Compaction { .. }
        ));
        // The summary did not land at the tail, so the last durable message is
        // still the one that was already there.
        assert_eq!(view.last_message_id.as_ref(), Some(&third.id));
    }

    #[test]
    fn compaction_of_the_tail_updates_last_message_id() {
        let ctx = Ctx::new();
        let header = header();
        let first = Message::user("first", 50, MessageSource::User);
        let second = Message::user("second", 51, MessageSource::User);
        let third = Message::user("third", 52, MessageSource::User);
        let events = vec![
            user_event(1, 50, &ctx, &first),
            user_event(2, 51, &ctx, &second),
            user_event(3, 52, &ctx, &third),
            compaction_event(
                4,
                53,
                &ctx,
                "cmp_0123456789abcdef",
                &[second.id.clone(), third.id.clone()],
                summary("summary", 53, "cmp_0123456789abcdef"),
            ),
        ];

        let view = fold(&header, &events);
        assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
        assert_eq!(view.messages.len(), 2);
        assert_eq!(view.messages[0].text(), "first");
        assert_eq!(view.messages[1].text(), "summary");
        assert_eq!(view.last_message_id.as_ref(), Some(&view.messages[1].id));
    }

    #[test]
    fn compaction_rejects_non_contiguous_covers() {
        let ctx = Ctx::new();
        let header = header();
        let first = Message::user("first", 60, MessageSource::User);
        let second = Message::user("second", 61, MessageSource::User);
        let third = Message::user("third", 62, MessageSource::User);
        let appended = summary("summary", 63, "cmp_0123456789abcdef");
        let appended_id = appended.id.clone();
        let events = vec![
            user_event(1, 60, &ctx, &first),
            user_event(2, 61, &ctx, &second),
            user_event(3, 62, &ctx, &third),
            compaction_event(
                4,
                63,
                &ctx,
                "cmp_0123456789abcdef",
                &[first.id.clone(), third.id.clone()],
                appended,
            ),
        ];

        let view = fold(&header, &events);
        // The view keeps every message and appends the summary, so nothing is lost.
        assert_eq!(view.messages.len(), 4);
        assert_eq!(view.issues.len(), 1);
        assert_eq!(view.issues[0].seq, 4);
        assert!(
            view.issues[0].detail.contains("not contiguous"),
            "detail: {}",
            view.issues[0].detail
        );
        assert_eq!(view.messages[3].text(), "summary");
        assert_eq!(view.last_message_id.as_ref(), Some(&appended_id));
    }

    #[test]
    fn compaction_rejects_unknown_message() {
        let ctx = Ctx::new();
        let header = header();
        let first = Message::user("first", 70, MessageSource::User);
        let unknown = MessageId::new();
        let events = vec![
            user_event(1, 70, &ctx, &first),
            compaction_event(
                2,
                71,
                &ctx,
                "cmp_0123456789abcdef",
                &[first.id.clone(), unknown],
                summary("summary", 71, "cmp_0123456789abcdef"),
            ),
        ];

        let view = fold(&header, &events);
        assert_eq!(view.messages.len(), 2);
        assert_eq!(view.issues.len(), 1);
        assert_eq!(view.issues[0].seq, 2);
        assert!(
            view.issues[0].detail.contains("not in the view"),
            "detail: {}",
            view.issues[0].detail
        );
        assert_eq!(view.messages[1].text(), "summary");
    }

    #[test]
    fn compaction_rejects_empty_and_duplicate_covers() {
        let ctx = Ctx::new();
        let header = header();
        let first = Message::user("first", 80, MessageSource::User);

        let empty = fold(
            &header,
            &[
                user_event(1, 80, &ctx, &first),
                compaction_event(
                    2,
                    81,
                    &ctx,
                    "cmp_0123456789abcdef",
                    &[],
                    summary("empty", 81, "cmp_0123456789abcdef"),
                ),
            ],
        );
        assert_eq!(empty.messages.len(), 2);
        assert_eq!(empty.issues.len(), 1);
        assert!(empty.issues[0].detail.contains("empty covers list"));

        let duplicate = fold(
            &header,
            &[
                user_event(1, 80, &ctx, &first),
                compaction_event(
                    2,
                    81,
                    &ctx,
                    "cmp_0123456789abcdef",
                    &[first.id.clone(), first.id.clone()],
                    summary("duplicate", 81, "cmp_0123456789abcdef"),
                ),
            ],
        );
        assert_eq!(duplicate.messages.len(), 2);
        assert_eq!(duplicate.issues.len(), 1);
        assert!(duplicate.issues[0].detail.contains("more than once"));
    }

    #[test]
    fn two_compactions_stack_in_order() {
        let ctx = Ctx::new();
        let header = header();
        let first = Message::user("first", 90, MessageSource::User);
        let second = Message::user("second", 91, MessageSource::User);
        let third = Message::user("third", 92, MessageSource::User);
        let fourth = Message::user("fourth", 93, MessageSource::User);
        let first_summary = summary("first summary", 94, "cmp_1111111111111111");
        let first_summary_id = first_summary.id.clone();
        let events = vec![
            user_event(1, 90, &ctx, &first),
            user_event(2, 91, &ctx, &second),
            user_event(3, 92, &ctx, &third),
            user_event(4, 93, &ctx, &fourth),
            compaction_event(
                5,
                94,
                &ctx,
                "cmp_1111111111111111",
                &[first.id.clone(), second.id.clone()],
                first_summary,
            ),
            compaction_event(
                6,
                95,
                &ctx,
                "cmp_2222222222222222",
                &[first_summary_id, third.id.clone()],
                summary("second summary", 95, "cmp_2222222222222222"),
            ),
        ];

        let view = fold(&header, &events);
        assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
        let texts: Vec<String> = view.messages.iter().map(Message::text).collect();
        assert_eq!(
            texts,
            vec!["second summary".to_string(), "fourth".to_string()]
        );
        assert_eq!(view.last_message_id.as_ref(), Some(&fourth.id));
    }

    #[test]
    fn goal_changed_records_the_goal_state() {
        let header = header();
        let events = vec![
            Event::new(
                1,
                10,
                EventIds::default(),
                EventKind::GoalChanged(GoalChangedData {
                    goal: Some(GoalData {
                        goal_id: "goal_0123456789abcdef".to_string(),
                        objective: "ship the projection registry".to_string(),
                        revision: 3,
                        status: "active".to_string(),
                    }),
                    rounds_started: 2,
                }),
            ),
            Event::new(
                2,
                11,
                EventIds::default(),
                EventKind::PlanMode(PlanModeData {
                    mode: "plan".to_string(),
                }),
            ),
        ];

        let view = fold(&header, &events);
        assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
        assert_eq!(
            view.state.goal,
            Some(GoalState {
                goal_id: "goal_0123456789abcdef".to_string(),
                objective: "ship the projection registry".to_string(),
                revision: 3,
                status: "active".to_string(),
                rounds_started: 2,
            })
        );
        assert_eq!(view.state.plan_mode.as_deref(), Some("plan"));
    }

    #[test]
    fn goal_changed_with_no_goal_clears_the_state() {
        let header = header();
        let events = vec![
            Event::new(
                1,
                10,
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
            ),
            Event::new(
                2,
                11,
                EventIds::default(),
                EventKind::GoalChanged(GoalChangedData {
                    goal: None,
                    rounds_started: 1,
                }),
            ),
        ];

        let view = fold(&header, &events);
        assert_eq!(view.state.goal, None);
        assert_eq!(view.state.plan_mode, None);
    }

    #[test]
    fn plan_mode_changes_track_the_latest_mode() {
        let header = header();
        let events = vec![
            Event::new(
                1,
                10,
                EventIds::default(),
                EventKind::PlanMode(PlanModeData {
                    mode: "plan".to_string(),
                }),
            ),
            Event::new(
                2,
                11,
                EventIds::default(),
                EventKind::PlanMode(PlanModeData {
                    mode: "execute".to_string(),
                }),
            ),
        ];

        let view = fold(&header, &events);
        assert_eq!(view.state.plan_mode.as_deref(), Some("execute"));
    }

    #[test]
    fn workspace_changes_replace_the_previous_diff() {
        let header = header();
        let events = vec![
            Event::new(
                1,
                10,
                EventIds::default(),
                EventKind::WorkspaceChanged(WorkspaceChangedData {
                    files: vec![WorkspaceFileData {
                        path: "src/lib.rs".to_string(),
                        status: "modified".to_string(),
                        additions: 2,
                        deletions: 1,
                    }],
                }),
            ),
            Event::new(
                2,
                11,
                EventIds::default(),
                EventKind::WorkspaceChanged(WorkspaceChangedData {
                    files: vec![WorkspaceFileData {
                        path: "notes.md".to_string(),
                        status: "added".to_string(),
                        additions: 5,
                        deletions: 0,
                    }],
                }),
            ),
        ];

        let view = fold(&header, &events);
        assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
        let diff = view.state.workspace.expect("workspace diff");
        assert_eq!(diff.files.len(), 1);
        assert_eq!(diff.files[0].path, "notes.md");
        assert_eq!(diff.files[0].status, "added");
        assert_eq!(diff.files[0].additions, 5);
    }

    #[test]
    fn task_state_upserts_in_place_and_keeps_handoffs() {
        let header = header();
        let events = vec![
            Event::new(
                1,
                10,
                EventIds::default(),
                EventKind::TaskState(TaskStateData {
                    task_id: "task_1".to_string(),
                    status: "pending".to_string(),
                    title: "first pass".to_string(),
                    assignee: None,
                    detail: None,
                }),
            ),
            Event::new(
                2,
                11,
                EventIds::default(),
                EventKind::TaskHandoff(TaskHandoffData {
                    task_id: "task_1".to_string(),
                    from: "agent-a".to_string(),
                    to: "agent-b".to_string(),
                    note: Some("take over".to_string()),
                }),
            ),
            Event::new(
                3,
                12,
                EventIds::default(),
                EventKind::TaskState(TaskStateData {
                    task_id: "task_1".to_string(),
                    status: "running".to_string(),
                    title: "second pass".to_string(),
                    assignee: Some("agent-b".to_string()),
                    detail: Some("halfway".to_string()),
                }),
            ),
            Event::new(
                4,
                13,
                EventIds::default(),
                EventKind::TaskState(TaskStateData {
                    task_id: "task_2".to_string(),
                    status: "pending".to_string(),
                    title: "a later task".to_string(),
                    assignee: None,
                    detail: None,
                }),
            ),
        ];

        let view = fold(&header, &events);
        assert!(view.issues.is_empty(), "{:?}", view.issues);
        assert_eq!(view.state.tasks.len(), 2);
        let first = &view.state.tasks[0];
        assert_eq!(first.task_id, "task_1");
        assert_eq!(first.title, "second pass");
        assert_eq!(first.status, "running");
        assert_eq!(first.assignee.as_deref(), Some("agent-b"));
        assert_eq!(first.detail.as_deref(), Some("halfway"));
        // The in-place update keeps the handoff history.
        assert_eq!(first.handoffs.len(), 1);
        assert_eq!(first.handoffs[0].from, "agent-a");
        assert_eq!(first.handoffs[0].to, "agent-b");
        assert_eq!(first.handoffs[0].note.as_deref(), Some("take over"));
        assert_eq!(first.handoffs[0].result, None);
        // A new task id appends at the tail.
        assert_eq!(view.state.tasks[1].task_id, "task_2");
    }

    #[test]
    fn task_handoff_without_a_state_event_leaves_a_placeholder() {
        let header = header();
        let events = vec![Event::new(
            1,
            10,
            EventIds::default(),
            EventKind::TaskHandoff(TaskHandoffData {
                task_id: "task_9".to_string(),
                from: "agent-a".to_string(),
                to: "agent-b".to_string(),
                note: None,
            }),
        )];

        let view = fold(&header, &events);
        assert_eq!(view.state.tasks.len(), 1);
        let placeholder = &view.state.tasks[0];
        assert_eq!(placeholder.task_id, "task_9");
        assert_eq!(placeholder.title, "");
        assert_eq!(placeholder.status, "pending");
        assert_eq!(placeholder.assignee, None);
        assert_eq!(placeholder.detail, None);
        assert_eq!(placeholder.handoffs.len(), 1);
        assert_eq!(placeholder.handoffs[0].result, None);
        assert_eq!(view.issues.len(), 1);
        assert!(
            view.issues[0].detail.contains("unknown task task_9"),
            "{}",
            view.issues[0].detail
        );
    }

    #[test]
    fn task_handoff_result_fills_the_most_recent_open_handoff() {
        let header = header();
        let handoff = |seq: i64, to: &str, note: &str| {
            Event::new(
                seq as u64,
                10 + seq,
                EventIds::default(),
                EventKind::TaskHandoff(TaskHandoffData {
                    task_id: "task_1".to_string(),
                    from: "agent-a".to_string(),
                    to: to.to_string(),
                    note: Some(note.to_string()),
                }),
            )
        };
        let result = |seq: i64, to: &str, ok: bool| {
            Event::new(
                seq as u64,
                10 + seq,
                EventIds::default(),
                EventKind::TaskHandoffResult(TaskHandoffResultData {
                    task_id: "task_1".to_string(),
                    from: "agent-a".to_string(),
                    to: to.to_string(),
                    ok,
                    detail: Some(format!("detail {seq}")),
                }),
            )
        };
        let events = vec![
            Event::new(
                1,
                10,
                EventIds::default(),
                EventKind::TaskState(TaskStateData {
                    task_id: "task_1".to_string(),
                    status: "running".to_string(),
                    title: "wire the task panel".to_string(),
                    assignee: Some("agent-a".to_string()),
                    detail: None,
                }),
            ),
            handoff(2, "agent-b", "one"),
            handoff(3, "agent-b", "two"),
            handoff(4, "agent-c", "three"),
            result(5, "agent-b", true),
        ];

        let view = fold(&header, &events);
        assert!(view.issues.is_empty(), "{:?}", view.issues);
        let handoffs = &view.state.tasks[0].handoffs;
        assert_eq!(handoffs.len(), 3);
        // Only the most recent open handoff for agent-a -> agent-b is filled.
        assert_eq!(handoffs[0].result, None);
        assert_eq!(handoffs[1].result, Some(true));
        assert_eq!(handoffs[1].result_detail.as_deref(), Some("detail 5"));
        assert_eq!(handoffs[2].result, None);
    }

    #[test]
    fn task_handoff_result_without_an_open_handoff_is_an_issue() {
        let header = header();
        let events = vec![
            Event::new(
                1,
                10,
                EventIds::default(),
                EventKind::TaskState(TaskStateData {
                    task_id: "task_1".to_string(),
                    status: "pending".to_string(),
                    title: "idle".to_string(),
                    assignee: None,
                    detail: None,
                }),
            ),
            Event::new(
                2,
                11,
                EventIds::default(),
                EventKind::TaskHandoffResult(TaskHandoffResultData {
                    task_id: "task_1".to_string(),
                    from: "agent-a".to_string(),
                    to: "agent-b".to_string(),
                    ok: true,
                    detail: None,
                }),
            ),
            Event::new(
                3,
                12,
                EventIds::default(),
                EventKind::TaskHandoffResult(TaskHandoffResultData {
                    task_id: "task_missing".to_string(),
                    from: "agent-a".to_string(),
                    to: "agent-b".to_string(),
                    ok: false,
                    detail: None,
                }),
            ),
        ];

        let view = fold(&header, &events);
        assert_eq!(view.issues.len(), 2);
        assert!(
            view.issues[0].detail.contains("matches no open"),
            "{}",
            view.issues[0].detail
        );
        assert!(
            view.issues[1].detail.contains("matches no open"),
            "{}",
            view.issues[1].detail
        );
        assert_eq!(view.state.tasks.len(), 1);
        assert!(view.state.tasks[0].handoffs.is_empty());
    }

    #[test]
    fn task_state_with_an_unknown_status_is_an_issue() {
        let header = header();
        let events = vec![Event::new(
            1,
            10,
            EventIds::default(),
            EventKind::TaskState(TaskStateData {
                task_id: "task_1".to_string(),
                status: "blocked".to_string(),
                title: "waiting".to_string(),
                assignee: None,
                detail: None,
            }),
        )];

        let view = fold(&header, &events);
        assert_eq!(view.issues.len(), 1);
        assert!(
            view.issues[0].detail.contains("unknown status"),
            "{}",
            view.issues[0].detail
        );
        // The event is still applied verbatim instead of being dropped.
        assert_eq!(view.state.tasks.len(), 1);
        assert_eq!(view.state.tasks[0].status, "blocked");
    }

    #[test]
    fn question_request_is_pending_once_until_answered() {
        let header = header();
        let call = CallId::new();
        let request = |seq: u64, ts: i64, question: &str| {
            Event::new(
                seq,
                ts,
                EventIds::default(),
                EventKind::QuestionRequested(QuestionRequestedData {
                    question_id: "qst_0123456789abcdef".to_string(),
                    question: question.to_string(),
                    options: vec!["yes".to_string(), "no".to_string()],
                    allow_custom: true,
                    tool_call_id: Some(call.clone()),
                }),
            )
        };

        // A replayed request for the same id must not stack a second entry.
        let view = fold(
            &header,
            &[request(1, 10, "Ship it?"), request(2, 11, "Again?")],
        );
        assert_eq!(view.state.pending_questions.len(), 1);
        let pending = &view.state.pending_questions[0];
        assert_eq!(pending.question, "Ship it?");
        assert_eq!(pending.options, vec!["yes".to_string(), "no".to_string()]);
        assert!(pending.allow_custom);
        assert_eq!(pending.tool_call_id.as_deref(), Some(call.as_str()));
        assert!(view.issues.is_empty());

        let answered = Event::new(
            3,
            12,
            EventIds::default(),
            EventKind::QuestionAnswered(QuestionAnsweredData {
                question_id: "qst_0123456789abcdef".to_string(),
                answer: Some("yes".to_string()),
                by: QuestionAnsweredBy::User,
            }),
        );
        let view = fold(&header, &[request(1, 10, "Ship it?"), answered]);
        assert!(view.state.pending_questions.is_empty());
        assert!(view.issues.is_empty());
    }

    #[test]
    fn answering_an_unknown_question_is_an_issue() {
        let header = header();
        let events = vec![Event::new(
            1,
            10,
            EventIds::default(),
            EventKind::QuestionAnswered(QuestionAnsweredData {
                question_id: "qst_0123456789abcdef".to_string(),
                answer: None,
                by: QuestionAnsweredBy::Timeout,
            }),
        )];

        let view = fold(&header, &events);
        assert!(view.state.pending_questions.is_empty());
        assert_eq!(view.issues.len(), 1);
        assert!(
            view.issues[0].detail.contains("unknown question"),
            "{}",
            view.issues[0].detail
        );
        assert_eq!(view.issues[0].seq, 1);
    }

    #[test]
    fn question_replay_is_deterministic() {
        let header = header();
        let request = |seq: u64, ts: i64, id: &str| {
            Event::new(
                seq,
                ts,
                EventIds::default(),
                EventKind::QuestionRequested(QuestionRequestedData {
                    question_id: id.to_string(),
                    question: "Which branch?".to_string(),
                    options: Vec::new(),
                    allow_custom: true,
                    tool_call_id: None,
                }),
            )
        };
        let events = vec![
            request(1, 10, "qst_0000000000000001"),
            request(2, 11, "qst_0000000000000002"),
            Event::new(
                3,
                12,
                EventIds::default(),
                EventKind::QuestionAnswered(QuestionAnsweredData {
                    question_id: "qst_0000000000000001".to_string(),
                    answer: Some("main".to_string()),
                    by: QuestionAnsweredBy::User,
                }),
            ),
        ];

        let first = fold(&header, &events);
        let second = fold(&header, &events);
        assert_eq!(first.state, second.state);
        assert_eq!(first.issues, second.issues);
        assert_eq!(first.state.pending_questions.len(), 1);
        assert_eq!(
            first.state.pending_questions[0].question_id,
            "qst_0000000000000002"
        );
    }

    #[test]
    fn a_denied_turn_folds_to_the_paired_result_only() {
        let ctx = Ctx::new();
        let header = header();
        let call = CallId::new();
        let result =
            Message::tool_result(call.as_str(), "denied by hook: policy says no", true, 21);
        let result_id = result.id.clone();
        let assistant = Message {
            role: Role::Assistant,
            content: vec![Part::ToolCall {
                id: call.as_str().to_string(),
                name: "write_file".to_string(),
                arguments: "{}".to_string(),
            }],
            ..Message::assistant(Vec::new(), 20, MessageSource::model("p", "m"))
        };
        let events = vec![
            Event::new(
                1,
                20,
                ctx.ids(),
                EventKind::TurnStarted(crate::event::Empty {}),
            ),
            Event::new(
                2,
                20,
                ctx.ids(),
                EventKind::AssistantMessage(AssistantMessageData {
                    message: assistant,
                    finish_reason: FinishReason::ToolCalls,
                }),
            ),
            Event::new(
                3,
                20,
                ctx.ids(),
                EventKind::ToolCall(ToolCallData {
                    call_id: call.clone(),
                    name: "write_file".to_string(),
                    arguments: "{}".to_string(),
                }),
            ),
            Event::new(
                4,
                21,
                ctx.ids(),
                EventKind::ToolResult(ToolResultData {
                    call_id: call.clone(),
                    message: result,
                    error_code: Some("hook_denied".to_string()),
                }),
            ),
            Event::new(
                5,
                21,
                ctx.ids(),
                EventKind::HookDenied(HookDeniedData {
                    hook: "policy".to_string(),
                    call: call.clone(),
                    tool: "write_file".to_string(),
                    reason: "policy says no".to_string(),
                }),
            ),
            Event::new(
                6,
                21,
                ctx.ids(),
                EventKind::TurnEnded(TurnEndedData {
                    reason: TurnReason::Completed,
                }),
            ),
        ];

        let view = fold(&header, &events);
        assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
        // The denial is an audit event: the turn folds to the assistant call and
        // its paired failed result, with no extra message and no repair.
        assert_eq!(view.messages.len(), 2);
        assert_eq!(view.messages[1].id, result_id);
        assert!(!view.messages[1].id.is_repair());
        assert!(view.messages[1].is_error);
        assert_eq!(view.messages[1].text(), "denied by hook: policy says no");
        assert_eq!(view.last_seq, 6);
    }
}
