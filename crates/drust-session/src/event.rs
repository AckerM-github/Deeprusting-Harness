//! The event payloads. `type` is the tag, `data` the payload object.

use serde::{Deserialize, Serialize};
use sha2::Digest;

use drust_core::{CallId, Message, MessageId};

/// Why a turn stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnReason {
    /// The model answered and no tool call is outstanding.
    Completed,
    /// A human or the process stopped the turn.
    Aborted {
        /// Who stopped it.
        by: AbortBy,
        /// Optional detail.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Something failed.
    Error {
        /// Human-readable failure.
        message: String,
        /// Stable code for programmatic handling.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// The step budget ran out.
    MaxSteps {
        /// Configured limit.
        limit: u32,
    },
    /// The token budget ran out.
    MaxTokens {
        /// Configured limit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u64>,
    },
    /// A policy blocked the turn before it could continue.
    Blocked {
        /// Why.
        message: String,
    },
}

/// Who aborted a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AbortBy {
    /// A human pressed stop.
    User,
    /// The provider stream broke.
    Provider,
    /// The owning process went away.
    Disposed,
}

/// Why the model stopped generating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// Natural end of message.
    Stop,
    /// The model wants tools.
    ToolCalls,
    /// The output token cap was hit.
    Length,
    /// The provider reported an error.
    Error,
    /// Generation was interrupted.
    Aborted,
    /// A safety filter stopped generation.
    ContentFilter,
}

/// Terminal status of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Still executing.
    Running,
    /// Finished successfully.
    Completed,
    /// Finished with an error.
    Failed,
    /// Cancelled by a human.
    Cancelled,
}

/// Outcome of an approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    /// The call may run.
    Allowed,
    /// The call must not run.
    Rejected,
    /// Nobody answered.
    Cancelled,
    /// No approver is configured.
    Unavailable,
}

/// Who a question's answer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionAnsweredBy {
    /// A human answered.
    User,
    /// The question timed out before anyone answered.
    Timeout,
    /// No answerer was available at all.
    Unavailable,
}

/// Execution state of one tool call, as recorded in a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    /// Requested, not started.
    Pending,
    /// Executing.
    Running,
    /// Finished successfully.
    Completed,
    /// Finished with an error.
    Failed,
}

/// Token, cost, and wall-clock accounting for one run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budgets {
    /// Prompt tokens billed across the run.
    pub input_tokens: u64,
    /// Completion tokens billed across the run.
    pub output_tokens: u64,
    /// Estimated cost in USD.
    pub cost_usd: f64,
    /// Tool calls executed.
    pub tool_calls: u32,
    /// Wall-clock duration.
    pub wall_ms: u64,
}

/// One tool call in a checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallRecord {
    /// Call id.
    pub call_id: CallId,
    /// Tool name.
    pub name: String,
    /// Current state.
    pub state: ToolCallStatus,
    /// Key used to deduplicate a retried call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// One approval in a checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRecord {
    /// Approval id.
    pub approval_id: String,
    /// Current state.
    pub outcome: ApprovalOutcome,
}

/// Payload of `run.started`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunStartedData {
    /// Provider serving the run.
    pub provider: String,
    /// Model serving the run.
    pub model: String,
}

/// Payload of `run.checkpoint`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCheckpointData {
    /// Highest seq durably written before this checkpoint.
    pub last_seq: u64,
    /// Status at checkpoint time.
    pub status: RunStatus,
    /// Running totals.
    pub budgets: Budgets,
    /// Every tool call of the run so far.
    pub tool_calls: Vec<ToolCallRecord>,
    /// Every approval decision of the run so far.
    pub approvals: Vec<ApprovalRecord>,
    /// Last durable message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_id: Option<MessageId>,
}

/// Payload of `run.finished`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunFinishedData {
    /// Final status.
    pub status: RunStatus,
    /// Why the last turn stopped.
    pub reason: TurnReason,
}

/// Payload of `turn.ended`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnEndedData {
    /// Why the turn stopped.
    pub reason: TurnReason,
}

/// Payload carrying a single message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageData {
    /// The message.
    pub message: Message,
}

/// Payload of `assistant.message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantMessageData {
    /// The message.
    pub message: Message,
    /// Why generation stopped.
    pub finish_reason: FinishReason,
}

/// Payload of `tool.call`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallData {
    /// Call id, shared with the assistant message and the result.
    pub call_id: CallId,
    /// Tool name.
    pub name: String,
    /// Raw JSON arguments, exactly as the model emitted them.
    pub arguments: String,
}

/// Payload of `tool.result`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolResultData {
    /// Call being answered.
    pub call_id: CallId,
    /// The result message.
    pub message: Message,
    /// Stable error code when the tool failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

/// Payload of `hook.denied`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookDeniedData {
    /// Name of the handler that vetoed the call.
    pub hook: String,
    /// Call that was vetoed.
    pub call: CallId,
    /// Tool name.
    pub tool: String,
    /// Why the call was vetoed; empty when the handler gave no reason.
    pub reason: String,
}

/// Payload of `model.selected`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSelectedData {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model: String,
}

/// Payload of `workspace.cwd_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CwdChangedData {
    /// New absolute working directory.
    pub cwd: String,
}

/// Payload of `approval.requested`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRequestedData {
    /// Approval id a decision will reference.
    pub approval_id: String,
    /// Call that needs approval.
    pub tool_call_id: CallId,
    /// Tool name.
    pub tool_name: String,
    /// Why approval is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Payload of `approval.decided`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalDecidedData {
    /// Approval id from the request.
    pub approval_id: String,
    /// What was decided.
    pub outcome: ApprovalOutcome,
}

/// Payload of `question.requested`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionRequestedData {
    /// Question id an answer will reference.
    pub question_id: String,
    /// The question shown to the user; must not be empty.
    #[serde(deserialize_with = "deserialize_question")]
    pub question: String,
    /// Options a user may pick from; empty means free-form only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Whether a free-form answer is accepted in addition to the options.
    #[serde(default = "allow_custom_by_default")]
    pub allow_custom: bool,
    /// Call that asked the question, when a tool asked it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<CallId>,
}

/// Payload of `question.answered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionAnsweredData {
    /// Question id from the request.
    pub question_id: String,
    /// The chosen option or free-form answer; absent when nobody answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// Who produced the answer, or why there is none.
    pub by: QuestionAnsweredBy,
}

/// Reject an empty question at the deserialization boundary.
fn deserialize_question<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let question = String::deserialize(deserializer)?;
    if question.is_empty() {
        return Err(serde::de::Error::custom("question must not be empty"));
    }
    Ok(question)
}

/// `allow_custom` defaults to true: an option list is a hint, not a cage.
fn allow_custom_by_default() -> bool {
    true
}

/// Prefix shared by every question id.
const QUESTION_ID_PREFIX: &str = "qst_";

/// Generate a fresh `qst_<16hex>` question id.
pub fn new_question_id() -> String {
    // Hash a random uuid instead of using it raw so the id has the same
    // 8-byte shape as every other hex id in the session schema.
    let digest = sha2::Sha256::digest(uuid::Uuid::new_v4().as_bytes());
    format!("{}{}", QUESTION_ID_PREFIX, hex::encode(&digest[..8]))
}

/// The deterministic question id for one tool call.
///
/// Derived, not random, for the same reason `approval_id_for` is: replaying the
/// same log twice must produce the same ids, so a retried or replayed call
/// deduplicates against its own earlier question.
pub fn question_id_for(call: &CallId) -> String {
    let digest = sha2::Sha256::digest(call.as_str().as_bytes());
    format!("{}{}", QUESTION_ID_PREFIX, hex::encode(&digest[..8]))
}

/// True when `value` is `qst_` followed by exactly 16 lowercase hex digits.
pub fn is_question_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix(QUESTION_ID_PREFIX) else {
        return false;
    };
    rest.len() == 16
        && rest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Payload of `message.replaced`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageReplacedData {
    /// Message being rewritten.
    pub message_id: MessageId,
    /// Replacement content.
    pub message: Message,
}

/// Payload of `compaction.done`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactionDoneData {
    /// Stable id for this compaction.
    pub compaction_id: String,
    /// Messages it replaces, contiguous and distinct.
    pub covers: Vec<MessageId>,
    /// The summary that stands in for them.
    pub message: Message,
}

/// Payload of `preset.selected`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetSelectedData {
    /// Preset id.
    pub preset: String,
    /// How it applies, e.g. replace or extend.
    pub mode: String,
    /// Revision of the preset definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// Preset it replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
}

/// Payload of `permission.policy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionPolicyData {
    /// Policy name.
    pub policy: String,
}

/// Payload of `sandbox.mode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxModeData {
    /// Sandbox mode name.
    pub mode: String,
}

/// Payload of `session.title`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TitleData {
    /// New title.
    pub title: String,
    /// Where it came from, e.g. user or model.
    pub source: String,
}

/// Payload of `session.forked`.
///
/// Recorded on the **source** session when a fork is created; the forked
/// session keeps its origin in the header (`parent_id` + `fork_at`) instead,
/// so the copy itself folds exactly like the prefix it was cut from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionForkedData {
    /// Session the prefix was copied from.
    pub from: String,
    /// Last event index (1-based) copied into the new session.
    pub at_event: u64,
    /// Session created by the fork.
    pub new_session: String,
}

/// A goal as recorded by `goal.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalData {
    /// Goal id.
    pub goal_id: String,
    /// What completing it means.
    pub objective: String,
    /// Bumped on every edit.
    pub revision: u64,
    /// active, paused, or done.
    pub status: String,
}

/// Payload of `goal.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalChangedData {
    /// The goal, or null when it was cleared.
    pub goal: Option<GoalData>,
    /// Automatic continuation rounds started.
    pub rounds_started: u32,
}

/// Payload of `plan.mode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanModeData {
    /// Plan mode name.
    pub mode: String,
}

/// One todo entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoData {
    /// Item text.
    pub content: String,
    /// pending, in_progress, or completed.
    pub status: String,
}

/// Payload of `todo.written`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoWrittenData {
    /// The whole list, replacing the previous one.
    pub todos: Vec<TodoData>,
}

/// One presented file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverableData {
    /// Path handed to the user.
    pub path: String,
    /// Optional caption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Payload of `deliverable.presented`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverablePresentedData {
    /// Files handed to the user.
    pub files: Vec<DeliverableData>,
}

/// Payload of `workspace.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceChangedData {
    /// Files the turn touched, relative to the repository root.
    pub files: Vec<WorkspaceFileData>,
}

/// One file inside `workspace.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFileData {
    /// Path relative to the repository root.
    pub path: String,
    /// One of added / modified / deleted / renamed / untracked.
    pub status: String,
    /// Lines added, 0 when git does not say.
    pub additions: u64,
    /// Lines removed, 0 when git does not say.
    pub deletions: u64,
}

/// Payload of `schedule.fired`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleFiredData {
    /// Id of the schedule that fired.
    pub schedule: String,
    /// When the run was due, UTC epoch seconds.
    pub scheduled_for: i64,
    /// Occurrences skipped because the app was not running.
    pub missed: u32,
}

/// Payload of `mcp.server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerData {
    /// Server name from mcp.toml.
    pub server: String,
    /// One of starting / ready / failed / stopped.
    pub state: String,
    /// Reason or stderr tail, when the state has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
/// Payload of `task.state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskStateData {
    /// Stable task id the log assigns.
    pub task_id: String,
    /// One of pending / running / completed / failed / cancelled.
    pub status: String,
    /// Human-facing task title.
    pub title: String,
    /// Who currently owns the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// Free-form progress detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Payload of `task.handoff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskHandoffData {
    /// Task being handed over.
    pub task_id: String,
    /// Who gives it up.
    pub from: String,
    /// Who takes it over.
    pub to: String,
    /// Optional context passed along with the handoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Payload of `task.handoff.result`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskHandoffResultData {
    /// Task whose handoff finished.
    pub task_id: String,
    /// Who gave it up.
    pub from: String,
    /// Who took it over.
    pub to: String,
    /// Whether the receiver accepted the handoff.
    pub ok: bool,
    /// Optional reason or outcome detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Payload of an event that carries nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

/// One recorded event, discriminated by `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum EventKind {
    /// A run began.
    #[serde(rename = "run.started")]
    RunStarted(RunStartedData),
    /// A durable progress marker.
    #[serde(rename = "run.checkpoint")]
    RunCheckpoint(RunCheckpointData),
    /// A run ended.
    #[serde(rename = "run.finished")]
    RunFinished(RunFinishedData),
    /// A turn began.
    #[serde(rename = "turn.started")]
    TurnStarted(Empty),
    /// A turn ended.
    #[serde(rename = "turn.ended")]
    TurnEnded(TurnEndedData),
    /// A step began.
    #[serde(rename = "step.started")]
    StepStarted(Empty),
    /// A step ended.
    #[serde(rename = "step.ended")]
    StepEnded(Empty),
    /// A human message.
    #[serde(rename = "user.message")]
    UserMessage(MessageData),
    /// A system prompt snapshot.
    #[serde(rename = "system.message")]
    SystemMessage(MessageData),
    /// A harness-injected capability notice.
    #[serde(rename = "developer.message")]
    DeveloperMessage(MessageData),
    /// A model message.
    #[serde(rename = "assistant.message")]
    AssistantMessage(AssistantMessageData),
    /// A tool was requested.
    #[serde(rename = "tool.call")]
    ToolCall(ToolCallData),
    /// A tool returned.
    #[serde(rename = "tool.result")]
    ToolResult(ToolResultData),
    /// A policy hook vetoed a tool call.
    #[serde(rename = "hook.denied")]
    HookDenied(HookDeniedData),
    /// Approval was requested.
    #[serde(rename = "approval.requested")]
    ApprovalRequested(ApprovalRequestedData),
    /// Approval was decided.
    #[serde(rename = "approval.decided")]
    ApprovalDecided(ApprovalDecidedData),
    /// A question was asked of the user.
    #[serde(rename = "question.requested")]
    QuestionRequested(QuestionRequestedData),
    /// A question was answered, or nobody could answer it.
    #[serde(rename = "question.answered")]
    QuestionAnswered(QuestionAnsweredData),
    /// The active model changed.
    #[serde(rename = "model.selected")]
    ModelSelected(ModelSelectedData),
    /// The working directory changed.
    #[serde(rename = "workspace.cwd_changed")]
    CwdChanged(CwdChangedData),
    /// A recorded message was rewritten in place.
    #[serde(rename = "message.replaced")]
    MessageReplaced(MessageReplacedData),
    /// Messages were folded into a summary.
    #[serde(rename = "compaction.done")]
    CompactionDone(CompactionDoneData),
    /// The active preset changed.
    #[serde(rename = "preset.selected")]
    PresetSelected(PresetSelectedData),
    /// The permission policy changed.
    #[serde(rename = "permission.policy")]
    PermissionPolicy(PermissionPolicyData),
    /// The sandbox mode changed.
    #[serde(rename = "sandbox.mode")]
    SandboxMode(SandboxModeData),
    /// The session title changed.
    #[serde(rename = "session.title")]
    SessionTitle(TitleData),
    /// A forked copy of this session was created.
    #[serde(rename = "session.forked")]
    SessionForked(SessionForkedData),
    /// The goal changed.
    #[serde(rename = "goal.changed")]
    GoalChanged(GoalChangedData),
    /// The plan mode changed.
    #[serde(rename = "plan.mode")]
    PlanMode(PlanModeData),
    /// The todo list was rewritten.
    #[serde(rename = "todo.written")]
    TodoWritten(TodoWrittenData),
    /// Files were presented.
    #[serde(rename = "deliverable.presented")]
    DeliverablePresented(DeliverablePresentedData),
    /// The turn changed files in the working tree.
    #[serde(rename = "workspace.changed")]
    WorkspaceChanged(WorkspaceChangedData),
    /// A schedule fired and started this session.
    #[serde(rename = "schedule.fired")]
    ScheduleFired(ScheduleFiredData),
    /// An MCP server changed state.
    #[serde(rename = "mcp.server")]
    McpServer(McpServerData),
    /// A task's state was recorded.
    #[serde(rename = "task.state")]
    TaskState(TaskStateData),
    /// A task changed hands.
    #[serde(rename = "task.handoff")]
    TaskHandoff(TaskHandoffData),
    /// A task handoff finished.
    #[serde(rename = "task.handoff.result")]
    TaskHandoffResult(TaskHandoffResultData),
}

impl EventKind {
    /// The wire name.
    pub fn name(&self) -> &'static str {
        match self {
            EventKind::RunStarted(_) => "run.started",
            EventKind::RunCheckpoint(_) => "run.checkpoint",
            EventKind::RunFinished(_) => "run.finished",
            EventKind::TurnStarted(_) => "turn.started",
            EventKind::TurnEnded(_) => "turn.ended",
            EventKind::StepStarted(_) => "step.started",
            EventKind::StepEnded(_) => "step.ended",
            EventKind::UserMessage(_) => "user.message",
            EventKind::SystemMessage(_) => "system.message",
            EventKind::DeveloperMessage(_) => "developer.message",
            EventKind::AssistantMessage(_) => "assistant.message",
            EventKind::ToolCall(_) => "tool.call",
            EventKind::ToolResult(_) => "tool.result",
            EventKind::HookDenied(_) => "hook.denied",
            EventKind::ApprovalRequested(_) => "approval.requested",
            EventKind::ApprovalDecided(_) => "approval.decided",
            EventKind::QuestionRequested(_) => "question.requested",
            EventKind::QuestionAnswered(_) => "question.answered",
            EventKind::ModelSelected(_) => "model.selected",
            EventKind::CwdChanged(_) => "workspace.cwd_changed",
            EventKind::MessageReplaced(_) => "message.replaced",
            EventKind::CompactionDone(_) => "compaction.done",
            EventKind::PresetSelected(_) => "preset.selected",
            EventKind::PermissionPolicy(_) => "permission.policy",
            EventKind::SandboxMode(_) => "sandbox.mode",
            EventKind::SessionTitle(_) => "session.title",
            EventKind::SessionForked(_) => "session.forked",
            EventKind::GoalChanged(_) => "goal.changed",
            EventKind::PlanMode(_) => "plan.mode",
            EventKind::TodoWritten(_) => "todo.written",
            EventKind::DeliverablePresented(_) => "deliverable.presented",
            EventKind::WorkspaceChanged(_) => "workspace.changed",
            EventKind::ScheduleFired(_) => "schedule.fired",
            EventKind::McpServer(_) => "mcp.server",
            EventKind::TaskState(_) => "task.state",
            EventKind::TaskHandoff(_) => "task.handoff",
            EventKind::TaskHandoffResult(_) => "task.handoff.result",
        }
    }

    /// Which correlation ids this event requires.
    pub fn correlation(&self) -> Correlation {
        match self {
            EventKind::RunStarted(_) | EventKind::RunCheckpoint(_) | EventKind::RunFinished(_) => {
                Correlation::RunOnly
            }
            EventKind::TurnStarted(_) | EventKind::TurnEnded(_) => Correlation::TurnOnly,
            EventKind::StepStarted(_)
            | EventKind::StepEnded(_)
            | EventKind::UserMessage(_)
            | EventKind::SystemMessage(_)
            | EventKind::DeveloperMessage(_)
            | EventKind::AssistantMessage(_)
            | EventKind::ToolCall(_)
            | EventKind::ToolResult(_)
            | EventKind::HookDenied(_)
            | EventKind::ApprovalRequested(_)
            | EventKind::ApprovalDecided(_) => Correlation::StepOnly,
            EventKind::ModelSelected(_)
            | EventKind::CwdChanged(_)
            | EventKind::MessageReplaced(_)
            | EventKind::CompactionDone(_)
            | EventKind::PresetSelected(_)
            | EventKind::PermissionPolicy(_)
            | EventKind::SandboxMode(_)
            | EventKind::SessionTitle(_)
            | EventKind::SessionForked(_)
            | EventKind::GoalChanged(_)
            | EventKind::PlanMode(_)
            | EventKind::TodoWritten(_)
            | EventKind::DeliverablePresented(_)
            | EventKind::TaskState(_)
            | EventKind::TaskHandoff(_)
            | EventKind::TaskHandoffResult(_)
            | EventKind::QuestionRequested(_)
            | EventKind::QuestionAnswered(_)
            | EventKind::WorkspaceChanged(_)
            | EventKind::ScheduleFired(_) => Correlation::Free,
            EventKind::McpServer(_) => Correlation::Free,
        }
    }

    /// True for events that must not appear inside a step.
    pub fn is_run_scoped(&self) -> bool {
        matches!(self.correlation(), Correlation::RunOnly)
    }

    /// True when the event must carry a run id.
    pub fn needs_run(&self) -> bool {
        !matches!(self.correlation(), Correlation::Free)
    }
}

/// Which envelope ids an event must (or must not) carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Correlation {
    /// run + trace required; turn and step forbidden.
    RunOnly,
    /// run + turn + trace required; step forbidden.
    TurnOnly,
    /// run + turn + step + trace all required.
    StepOnly,
    /// Nothing required, nothing forbidden.
    Free,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_payload_events_serialize_with_data_object() {
        let event = EventKind::TurnStarted(Empty {});
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(json, r#"{"type":"turn.started","data":{}}"#);
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event);
    }

    #[test]
    fn turn_ended_carries_a_kind_tag() {
        let event = EventKind::TurnEnded(TurnEndedData {
            reason: TurnReason::MaxSteps { limit: 25 },
        });
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""type":"turn.ended""#), "{json}");
        assert!(
            json.contains(r#""reason":{"kind":"max_steps","limit":25}"#),
            "{json}"
        );
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event);
    }

    #[test]
    fn task_events_round_trip_through_the_wire() {
        let state = EventKind::TaskState(TaskStateData {
            task_id: "task_0123456789abcdef".to_string(),
            status: "running".to_string(),
            title: "render the task panel".to_string(),
            assignee: Some("agent-1".to_string()),
            detail: Some("wiring events".to_string()),
        });
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains(r#""type":"task.state""#), "{json}");
        assert!(
            json.contains(r#""task_id":"task_0123456789abcdef""#),
            "{json}"
        );
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, state);
        assert_eq!(
            EventKind::TaskState(TaskStateData {
                task_id: "t".to_string(),
                status: "pending".to_string(),
                title: "t".to_string(),
                assignee: None,
                detail: None,
            })
            .correlation(),
            Correlation::Free
        );

        let handoff = EventKind::TaskHandoff(TaskHandoffData {
            task_id: "task_0123456789abcdef".to_string(),
            from: "agent-1".to_string(),
            to: "agent-2".to_string(),
            note: Some("finish the projection".to_string()),
        });
        let json = serde_json::to_string(&handoff).unwrap();
        assert!(json.contains(r#""type":"task.handoff""#), "{json}");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, handoff);

        let result = EventKind::TaskHandoffResult(TaskHandoffResultData {
            task_id: "task_0123456789abcdef".to_string(),
            from: "agent-1".to_string(),
            to: "agent-2".to_string(),
            ok: false,
            detail: Some("out of budget".to_string()),
        });
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains(r#""type":"task.handoff.result""#), "{json}");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, result);
    }

    #[test]
    fn workspace_and_schedule_events_round_trip_through_the_wire() {
        let changed = EventKind::WorkspaceChanged(WorkspaceChangedData {
            files: vec![WorkspaceFileData {
                path: "src/lib.rs".to_string(),
                status: "modified".to_string(),
                additions: 12,
                deletions: 3,
            }],
        });
        let json = serde_json::to_string(&changed).unwrap();
        assert!(json.contains(r#""type":"workspace.changed""#), "{json}");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, changed);
        assert_eq!(changed.name(), "workspace.changed");
        assert_eq!(changed.correlation(), Correlation::Free);

        let fired = EventKind::ScheduleFired(ScheduleFiredData {
            schedule: "sch_0123456789abcdef".to_string(),
            scheduled_for: 1_700_000_000,
            missed: 2,
        });
        let json = serde_json::to_string(&fired).unwrap();
        assert!(json.contains(r#""type":"schedule.fired""#), "{json}");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, fired);
        assert_eq!(fired.name(), "schedule.fired");
        assert_eq!(fired.correlation(), Correlation::Free);
    }

    #[test]
    fn task_state_omits_absent_optional_fields() {
        let state = EventKind::TaskState(TaskStateData {
            task_id: "task_0123456789abcdef".to_string(),
            status: "pending".to_string(),
            title: "no owner yet".to_string(),
            assignee: None,
            detail: None,
        });
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(
            json,
            r#"{"type":"task.state","data":{"task_id":"task_0123456789abcdef","status":"pending","title":"no owner yet"}}"#
        );
    }

    #[test]
    fn unknown_event_type_is_rejected() {
        let json = r#"{"type":"telepathy.fired","data":{}}"#;
        assert!(serde_json::from_str::<EventKind>(json).is_err());
    }

    #[test]
    fn correlation_groups_are_stable() {
        assert_eq!(
            EventKind::RunStarted(RunStartedData {
                provider: "p".into(),
                model: "m".into()
            })
            .correlation(),
            Correlation::RunOnly
        );
        assert_eq!(
            EventKind::StepStarted(Empty {}).correlation(),
            Correlation::StepOnly
        );
        assert_eq!(
            EventKind::ModelSelected(ModelSelectedData {
                provider: "p".into(),
                model: "m".into()
            })
            .correlation(),
            Correlation::Free
        );
    }

    #[test]
    fn question_events_round_trip_through_the_wire() {
        let call = CallId::new();
        let requested = EventKind::QuestionRequested(QuestionRequestedData {
            question_id: "qst_0123456789abcdef".to_string(),
            question: "Which branch should I use?".to_string(),
            options: vec!["main".to_string(), "release".to_string()],
            allow_custom: false,
            tool_call_id: Some(call),
        });
        let json = serde_json::to_string(&requested).unwrap();
        assert!(json.contains(r#""type":"question.requested""#), "{json}");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, requested);
        assert_eq!(requested.name(), "question.requested");
        assert_eq!(requested.correlation(), Correlation::Free);

        let answered = EventKind::QuestionAnswered(QuestionAnsweredData {
            question_id: "qst_0123456789abcdef".to_string(),
            answer: Some("main".to_string()),
            by: QuestionAnsweredBy::User,
        });
        let json = serde_json::to_string(&answered).unwrap();
        assert!(json.contains(r#""type":"question.answered""#), "{json}");
        assert!(json.contains(r#""by":"user""#), "{json}");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, answered);
        assert_eq!(answered.name(), "question.answered");
        assert_eq!(answered.correlation(), Correlation::Free);

        for (by, wire) in [
            (QuestionAnsweredBy::Timeout, "timeout"),
            (QuestionAnsweredBy::Unavailable, "unavailable"),
        ] {
            let event = EventKind::QuestionAnswered(QuestionAnsweredData {
                question_id: "qst_0123456789abcdef".to_string(),
                answer: None,
                by,
            });
            let json = serde_json::to_string(&event).unwrap();
            assert!(json.contains(&format!(r#""by":"{wire}""#)), "{json}");
            // An absent answer is omitted rather than written as null.
            assert!(!json.contains(r#""answer""#), "{json}");
        }
    }

    #[test]
    fn question_request_defaults_options_and_allow_custom() {
        let json = r#"{"type":"question.requested","data":{"question_id":"qst_0123456789abcdef","question":"Deploy?"}}"#;
        let EventKind::QuestionRequested(data) = serde_json::from_str::<EventKind>(json).unwrap()
        else {
            panic!("expected question.requested");
        };
        assert!(data.options.is_empty());
        assert!(data.allow_custom);
        assert_eq!(data.tool_call_id, None);
    }

    #[test]
    fn empty_question_is_rejected() {
        let json = r#"{"type":"question.requested","data":{"question_id":"qst_0123456789abcdef","question":""}}"#;
        assert!(serde_json::from_str::<EventKind>(json).is_err());
    }

    #[test]
    fn question_request_omits_empty_options() {
        let event = EventKind::QuestionRequested(QuestionRequestedData {
            question_id: "qst_0123456789abcdef".to_string(),
            question: "Deploy?".to_string(),
            options: Vec::new(),
            allow_custom: true,
            tool_call_id: None,
        });
        let json = serde_json::to_string(&event).unwrap();
        assert!(!json.contains("options"), "{json}");
        assert!(!json.contains("tool_call_id"), "{json}");
        assert!(json.contains(r#""allow_custom":true"#), "{json}");
    }

    #[test]
    fn question_answer_rejects_unknown_by() {
        let json = r#"{"type":"question.answered","data":{"question_id":"qst_0123456789abcdef","answer":"yes","by":"robot"}}"#;
        assert!(serde_json::from_str::<EventKind>(json).is_err());
    }

    #[test]
    fn question_ids_are_well_formed_and_stable() {
        let generated = new_question_id();
        assert!(is_question_id(&generated), "{generated}");
        assert_eq!(generated.len(), "qst_".len() + 16);
        assert_ne!(generated, new_question_id());

        let call = CallId::new();
        let derived = question_id_for(&call);
        assert!(is_question_id(&derived), "{derived}");
        assert_eq!(derived, question_id_for(&call));

        assert!(!is_question_id("qst_0123456789ABCDEF"));
        assert!(!is_question_id("apv_0123456789abcdef"));
        assert!(!is_question_id("qst_0123456789abcde"));
        assert!(!is_question_id(""));
    }

    #[test]
    fn hook_denied_round_trips_and_is_step_scoped() {
        let call = CallId::new();
        let event = EventKind::HookDenied(HookDeniedData {
            hook: "policy".to_string(),
            call: call.clone(),
            tool: "shell".to_string(),
            reason: "rm -rf is not allowed".to_string(),
        });
        let json = serde_json::to_string(&event).unwrap();
        let wire: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(wire["type"], "hook.denied");
        assert_eq!(wire["data"]["call"], call.as_str());
        assert_eq!(wire["data"]["tool"], "shell");
        assert_eq!(wire["data"]["hook"], "policy");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event);
        assert_eq!(event.name(), "hook.denied");
        assert_eq!(event.correlation(), Correlation::StepOnly);
    }

    #[test]
    fn hook_denied_accepts_an_empty_reason() {
        let call = CallId::new();
        let data = HookDeniedData {
            hook: "policy".to_string(),
            call: call.clone(),
            tool: "shell".to_string(),
            reason: String::new(),
        };
        let json = serde_json::to_string(&EventKind::HookDenied(data)).unwrap();
        let back: EventKind = serde_json::from_str(&json).unwrap();
        let EventKind::HookDenied(data) = back else {
            panic!("expected hook.denied");
        };
        assert_eq!(data.call, call);
        assert!(data.reason.is_empty());
    }
}
