//! 折叠：把事件日志纯投影成下游所需的一切。
//!
//! 本模块负责把事件流折成模型看到的消息列表与 UI 渲染的状态，涵盖消息替换、
//! 压缩（compaction）、任务与交接、待批准/待回答项、工作区 diff。它不负责读写
//! 日志、不做 I/O、不看时钟、不联网，因此同一份日志重放必得同一视图；无法解释
//! 的事件不中止折叠，而是记入 FoldIssue 交由上层判定。

use std::collections::{BTreeMap, BTreeSet};

use drust_core::{Message, MessageId, Part, Role, TurnId};

use crate::envelope::Event;
use crate::event::{
    CompactionDoneData, EventKind, TaskHandoffData, TaskHandoffResultData, TaskStateData,
    TurnReason,
};
use crate::header::SessionHeader;

/// 一条待办事项，来自 `todo.written` 事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    /// 事项正文。
    pub content: String,
    /// 取值为 pending / in_progress / completed 之一。
    pub status: String,
}

/// Agent 交付给用户的文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deliverable {
    /// 相对于会话 cwd 的路径，也可能是绝对路径。
    pub path: String,
    /// 可选的说明文字。
    pub description: Option<String>,
}

/// 运行目标，来自 `goal.changed` 事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalState {
    /// 日志分配的稳定 goal id。
    pub goal_id: String,
    /// 展示给用户的目标文本。
    pub objective: String,
    /// 记录该状态时 goal 所处的 revision。
    pub revision: u64,
    /// 取值为 active / paused / done 之一。
    pub status: String,
    /// 该 goal 至今已启动的模型轮数。
    pub rounds_started: u32,
}

/// 任务上的一条交接记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskHandoff {
    /// 交出任务的一方。
    pub from: String,
    /// 接手任务的一方。
    pub to: String,
    /// 交接触带的上下文，可为空。
    pub note: Option<String>,
    /// 接收方是否接受；结果事件写入前为 `None`。
    pub result: Option<bool>,
    /// 结果事件里的可选原因或结果说明。
    pub result_detail: Option<String>,
}

/// 一条任务视图，由 `task.state` 与交接事件累积而成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskView {
    /// 日志分配的稳定 task id。
    pub task_id: String,
    /// 面向用户的任务标题。
    pub title: String,
    /// 取值为 pending / running / completed / failed / cancelled 之一。
    pub status: String,
    /// 当前负责人。
    pub assignee: Option<String>,
    /// 自由格式的进度说明。
    pub detail: Option<String>,
    /// 按记录顺序排列的交接历史。
    pub handoffs: Vec<TaskHandoff>,
}

/// 从状态类事件累积出的会话级状态。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionState {
    /// 服务该会话的 provider。
    pub provider: Option<String>,
    /// 服务该会话的 model。
    pub model: Option<String>,
    /// 工具解析路径所依据的工作目录。
    pub cwd: Option<String>,
    /// 面向用户的会话标题。
    pub title: Option<String>,
    /// 当前待办列表。
    pub todos: Vec<TodoItem>,
    /// 已交付给用户的文件。
    pub deliverables: Vec<Deliverable>,
    /// 任务面板条目，按各自首个状态事件出现的顺序排列。
    pub tasks: Vec<TaskView>,
    /// 生效中的 plan mode；日志未开启时为 `None`。
    pub plan_mode: Option<String>,
    /// 当前运行目标；未设置时为 `None`。
    pub goal: Option<GoalState>,
    /// 日志中已问未答的问题，按提问顺序排列。
    pub pending_questions: Vec<PendingQuestion>,
    /// 最近一轮改动过的文件，按 git 的汇报。
    pub workspace: Option<WorkspaceDiff>,
}

/// 一轮对话结束后工作区留下的 diff。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceDiff {
    /// 文件列表，按 git 列出的顺序。
    pub files: Vec<WorkspaceFile>,
}

/// [WorkspaceDiff] 里的一个改动文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceFile {
    /// 相对于仓库根目录的路径。
    pub path: String,
    /// 取值为 added / modified / deleted / renamed / untracked 之一。
    pub status: String,
    /// 新增行数。
    pub additions: u64,
    /// 删除行数。
    pub deletions: u64,
}

/// 日志中已请求但尚未裁决的批准。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    /// 裁决事件将引用的 approval id。
    pub approval_id: String,
    /// 等待该裁决的工具调用 id。
    pub tool_call_id: Option<String>,
    /// 工具名。
    pub tool_name: Option<String>,
    /// 请求批准的理由。
    pub reason: Option<String>,
}

/// 日志中已问但尚未回答的问题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingQuestion {
    /// 回答事件将引用的 question id。
    pub question_id: String,
    /// 展示给用户的问题正文。
    pub question: String,
    /// 用户可选的选项；为空表示只能自由作答。
    pub options: Vec<String>,
    /// 除选项外是否还接受自由作答。
    pub allow_custom: bool,
    /// 提问的工具调用 id；由工具提问时才有值。
    pub tool_call_id: Option<String>,
}

/// 折叠过程中发现但可恢复的异常。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldIssue {
    /// 引发该异常的触发事件 seq；未知时为 0。
    pub seq: u64,
    /// 具体问题描述。
    pub detail: String,
}

/// 由一份日志推导出的全部结果。
#[derive(Debug, Clone, Default)]
pub struct SessionView {
    /// 按顺序排列的消息，含折叠期修复出的消息。
    pub messages: Vec<Message>,
    /// 累积出的会话状态。
    pub state: SessionState,
    /// 仍在等待裁决的批准。
    pub pending_approvals: Vec<PendingApproval>,
    /// 已见到的最大事件 seq。
    pub last_seq: u64,
    /// 最近记录的消息 id。
    pub last_message_id: Option<MessageId>,
    /// 折叠期间发现的可恢复异常。
    pub issues: Vec<FoldIssue>,
}

impl SessionView {
    /// 最后一条 assistant 消息的文本；没有时返回 `None`。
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

/// 把会话头与事件日志投影成视图。
///
/// # Invariants
///
/// 纯函数：不读时钟、不做 I/O，视图只依赖入参，同一日志重放结果相同。
/// 引用不存在对象的事件不报错，而是写入 `SessionView::issues` 继续折叠。
pub fn fold(header: &SessionHeader, events: &[Event]) -> SessionView {
    let mut view = SessionView {
        state: SessionState {
            cwd: Some(header.cwd.clone()),
            ..SessionState::default()
        },
        ..SessionView::default()
    };
    // turn id -> 结束原因；message_turn 记录每条消息归属的 turn，供末尾配对修复用。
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
                // 重放或重试的同一次调用可能重复发出同一个问题；以首次提问为准，
                // 否则待答列表会出现重复条目。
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
            // 替换只改正文与错误标记，不改变消息在列表中的位置。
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
            // 以下事件只影响运行期审计与元信息，不参与本视图的状态投影。
            EventKind::RunStarted(_)
            | EventKind::RunCheckpoint(_)
            | EventKind::RunFinished(_)
            | EventKind::StepStarted(_)
            | EventKind::StepEnded(_)
            | EventKind::ToolCall(_)
            | EventKind::HookDenied(_)
            | EventKind::InterceptorApplied(_)
            | EventKind::InterceptorDenied(_)
            | EventKind::PresetSelected(_)
            | EventKind::PermissionPolicy(_)
            | EventKind::SandboxMode(_)
            | EventKind::ScheduleFired(_)
            | EventKind::McpServer(_) => {}
            // fork 标记只描述血缘关系，不改变任何投影状态。
            EventKind::SessionForked(_) => {}
        }
    }

    view.pending_approvals = pending.into_values().collect();
    // 压缩可能切掉 tool.call 与 tool.result 中的一侧，重放也可能丢半边；
    // 收尾统一补配对，避免模型看到孤立的工具调用或结果。
    repair_tool_pairs(&mut view, &message_turn, &turns);
    view
}

fn push_message(
    view: &mut SessionView,
    // 消息顺序严格跟随日志顺序，同时记住所属 turn，供之后配对修复使用。
    message_turn: &mut Vec<Option<TurnId>>,
    message: &Message,
    event: &Event,
) {
    view.messages.push(message.clone());
    view.last_message_id = Some(message.id.clone());
    message_turn.push(event.ids.turn_id.clone());
}

fn replace_message(view: &mut SessionView, event: &Event, id: &MessageId, message: &Message) {
    // 找不到目标消息说明日志有缺口，但替换内容仍然有价值：记录 issue 后照常继续。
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

/// `task.state` 事件允许携带的状态取值。
const TASK_STATUSES: [&str; 5] = ["pending", "running", "completed", "failed", "cancelled"];

/// 应用 `task.state`：已存在的任务就地更新，否则追加新条目。
///
/// 就地更新会保留交接历史，因此一次状态变更不会抹掉之前的 handoff。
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

/// 应用 `task.handoff`：追加到对应任务；若还没见过该任务的 state 事件，
/// 先建一个占位任务并记录 issue，保证交接信息不丢。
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

/// 应用 `task.handoff.result`：填充同一对 from/to 之间最近一条尚未出结果的交接。
///
/// 从后往前找，使重试产生的重复交接先匹配到最新的那条。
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

/// 应用 `compaction.done`：摘要顶替被它覆盖的那段消息。
///
/// 被覆盖的消息就地删除，摘要插在第一个被删位置，前后顺序因此保持不变。若
/// `covers` 无法解析成可用的连续区间，则记录 issue 并把摘要追加到末尾——日志
/// 仍是唯一权威，视图也仍可恢复。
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
            // 只有落在队尾的摘要才算最后一条持久消息；不在队尾时 last_message_id 不变。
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

/// 把 `covers` 列表定位成视图中的连续半开区间。
///
/// 列表为空、id 重复、id 不在视图中、或位置不相邻时返回英文原因串，由调用方
/// 记为 FoldIssue 并回退到“追加摘要”的恢复路径。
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
    // 排序后若首尾距离恰好等于元素个数，说明这些下标刚好覆盖一段连续区间。
    if indices[indices.len() - 1] != end - 1 {
        return Err(format!(
            "compaction.done covers messages that are not contiguous in the view (indices {indices:?})"
        ));
    }
    Ok((start, end))
}

/// 为被中断的 turn 里始终没有结果的工具调用补一条派生结果。
///
/// 只补消息、不改日志：补齐后的视图仍可被再次折叠，且补出的结果带 repair 标记，
/// 能和真正由工具写下的结果区分开。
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

        // 先吸收紧跟在调用之后的结果消息，再为始终没出现的结果推导补全。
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
        // 非正常结束的 turn 里缺结果是预期内的（被中断）；正常完成却缺结果说明
        // 日志本身不完整，需额外记一条 issue 以便排查。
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
                    // id 非法时无法构造修复结果，只能记录后跳过，不丢失调用本身。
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
    //! 折叠纯函数的行为测试。
    //!
    //! 覆盖顺序折叠、消息替换、压缩区间校验与堆叠、goal / plan mode / workspace
    //! 状态、任务交接、待答问题，以及工具调用配对修复；每个测试自建事件日志，
    //! 只断言投影结果，不触碰磁盘与时钟。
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

    // 顺序折叠一轮简单对话：消息、seq 与初始 cwd 都正确。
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

    // 被中止的 turn 里没有结果的调用会补一条配对失败结果，而不是留孤儿调用。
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

    // message.replaced 就地改写正文，消息数量与顺序不变。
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

    // 压缩在被覆盖区间原位换成摘要；摘要不在队尾时 last_message_id 保持不变。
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
        // 摘要没有落在队尾，因此最后一条持久消息仍是原来那条。
        assert_eq!(view.last_message_id.as_ref(), Some(&third.id));
    }

    // 压缩覆盖尾部时 last_message_id 改为摘要消息。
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

    // covers 不连续时记 issue 并把摘要追加到末尾，消息一条不丢。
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
        // 视图保留全部消息并追加摘要，因此没有内容丢失。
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

    // covers 指向视图中不存在的消息时记 issue 并追加摘要。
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

    // 空 covers 与重复 covers 都按可恢复异常处理。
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

    // 两次压缩依次生效，第二次可覆盖第一次产生的摘要。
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

    // goal.changed 记录目标与已启动轮数，plan mode 另行记录。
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

    // goal.changed 携带 None 时清空目标与 plan mode。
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

    // plan mode 多次切换时保留最新模式。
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

    // 新的 workspace.changed 整体替换上一轮 diff。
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

    // task.state 就地更新同一任务并保留交接历史，新任务追加到尾部。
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
        // 就地更新保留了交接历史。
        assert_eq!(first.handoffs.len(), 1);
        assert_eq!(first.handoffs[0].from, "agent-a");
        assert_eq!(first.handoffs[0].to, "agent-b");
        assert_eq!(first.handoffs[0].note.as_deref(), Some("take over"));
        assert_eq!(first.handoffs[0].result, None);
        // 新 task id 追加到列表尾部。
        assert_eq!(view.state.tasks[1].task_id, "task_2");
    }

    // 未见 state 的交接会建占位任务并记 issue。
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

    // 结果只填同一对 from/to 最近一条未决交接。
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
        // 只填 agent-a -> agent-b 最近一条未决交接。
        assert_eq!(handoffs[0].result, None);
        assert_eq!(handoffs[1].result, Some(true));
        assert_eq!(handoffs[1].result_detail.as_deref(), Some("detail 5"));
        assert_eq!(handoffs[2].result, None);
    }

    // 匹配不到交接或匹配不到任务的 result 各记一条 issue。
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

    // 未知任务状态记 issue，但事件仍照原样应用。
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
        // 事件仍按原样应用，没有被丢弃。
        assert_eq!(view.state.tasks.len(), 1);
        assert_eq!(view.state.tasks[0].status, "blocked");
    }

    // 同一问题重复请求只保留首次；回答后从待答列表移除。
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

    // 回答未知问题时记一条 issue。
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

    // 同一日志两次折叠得到相同状态与 issues，验证纯函数性。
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

    // hook 拒绝属于审计事件：turn 只折出工具调用与其失败结果，不补消息也不修复。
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

    // 拦截审计事件是显式 no-op：折叠不改消息、状态与 issue，只推进 last_seq。
    #[test]
    fn interceptor_audit_events_fold_as_explicit_no_ops() {
        let ctx = Ctx::new();
        let header = header();
        let call = CallId::new();
        let events = vec![
            Event::new(
                1,
                10,
                ctx.ids(),
                EventKind::TurnStarted(crate::event::Empty {}),
            ),
            Event::new(
                2,
                10,
                ctx.ids(),
                EventKind::UserMessage(MessageData {
                    message: Message::user("hi", 10, MessageSource::User),
                }),
            ),
            Event::new(
                3,
                11,
                ctx.ids(),
                EventKind::InterceptorApplied(crate::event::InterceptorAppliedData {
                    plugin_id: "redactor".to_string(),
                    point: "tool_post".to_string(),
                    fields: vec!["content".to_string()],
                    call_id: Some(call.clone()),
                    tool: Some("read_file".to_string()),
                }),
            ),
            Event::new(
                4,
                11,
                ctx.ids(),
                EventKind::InterceptorDenied(crate::event::InterceptorDeniedData {
                    plugin_id: "policy".to_string(),
                    point: "tool_pre".to_string(),
                    code: "blocked_command".to_string(),
                    message: "rm -rf is not allowed".to_string(),
                    call_id: Some(call),
                    tool: Some("shell".to_string()),
                }),
            ),
            Event::new(
                5,
                12,
                ctx.ids(),
                EventKind::TurnEnded(TurnEndedData {
                    reason: TurnReason::Completed,
                }),
            ),
        ];

        let view = fold(&header, &events);
        assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
        assert_eq!(view.messages.len(), 1);
        assert_eq!(view.messages[0].text(), "hi");
        assert_eq!(
            view.state,
            SessionState {
                cwd: Some(header.cwd.clone()),
                ..SessionState::default()
            }
        );
        assert_eq!(view.last_seq, 5);
    }
}
