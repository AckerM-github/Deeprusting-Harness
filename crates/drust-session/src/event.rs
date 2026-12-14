//! 事件载荷的定义。`type` 是标签，`data` 是载荷对象。
//!
//! 本文件只负责线上形状与关联规则，不负责折叠语义（见 fold）或文件读写（见
//! reader/writer）。两个不变量：写侧的事件类型集合是闭集，未知 `type` 一律拒绝；
//! 每种事件必须携带且只能携带 [Correlation] 规定的关联 ID。
//!
//! 读侧反过来要容忍未知类型：回滚到旧版本后仍要能打开新版本写出的会话，
//! 所以 reader 会跳过未知事件并告警（见 reader::SkippedEvent），而不是让整份日志打不开。

use serde::{Deserialize, Serialize};
use sha2::Digest;

use drust_core::{CallId, Message, MessageId};

/// turn 停止的原因。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnReason {
    /// 模型已作答，且没有未完成的工具调用。
    Completed,
    /// 人类或进程中止了该 turn。
    Aborted {
        /// 中止发起方。
        by: AbortBy,
        /// 可选的补充说明。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// 出错导致 turn 结束。
    Error {
        /// 面向人的失败描述。
        message: String,
        /// 供程序判断的稳定错误码。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// step 预算耗尽。
    MaxSteps {
        /// 配置的上限。
        limit: u32,
    },
    /// token 预算耗尽。
    MaxTokens {
        /// 配置的上限；未设置时为 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u64>,
    },
    /// 策略在 turn 继续之前将其拦截。
    Blocked {
        /// 拦截原因。
        message: String,
    },
}

/// 中止 turn 的发起方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AbortBy {
    /// 人类按下停止。
    User,
    /// provider 的流中断。
    Provider,
    /// 所属进程消失。
    Disposed,
}

/// 模型停止生成的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// 消息自然结束。
    Stop,
    /// 模型要求调用工具。
    ToolCalls,
    /// 达到输出 token 上限。
    Length,
    /// provider 报告错误。
    Error,
    /// 生成被中断。
    Aborted,
    /// 安全过滤中止了生成。
    ContentFilter,
}

/// run 的终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// 仍在执行。
    Running,
    /// 成功结束。
    Completed,
    /// 以错误结束。
    Failed,
    /// 被人类取消。
    Cancelled,
}

/// 审批请求的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    /// 允许执行该调用。
    Allowed,
    /// 禁止执行该调用。
    Rejected,
    /// 无人作答。
    Cancelled,
    /// 没有配置审批者。
    Unavailable,
}

/// 问题的回答来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionAnsweredBy {
    /// 人类作答。
    User,
    /// 无人作答前已超时。
    Timeout,
    /// 根本没有可用的作答者。
    Unavailable,
}

/// 单个工具调用的执行状态，记录在 checkpoint 里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    /// 已请求，尚未开始。
    Pending,
    /// 执行中。
    Running,
    /// 成功完成。
    Completed,
    /// 以错误结束。
    Failed,
}

/// 单次 run 的 token、费用与耗时统计。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budgets {
    /// 整个 run 计费的 prompt token 数。
    pub input_tokens: u64,
    /// 整个 run 计费的 completion token 数。
    pub output_tokens: u64,
    /// 估算费用，单位美元。
    pub cost_usd: f64,
    /// 已执行的工具调用次数。
    pub tool_calls: u32,
    /// 实际耗时，单位毫秒。
    pub wall_ms: u64,
}

/// checkpoint 里的一个工具调用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallRecord {
    /// 调用 ID。
    pub call_id: CallId,
    /// 工具名。
    pub name: String,
    /// 当前状态。
    pub state: ToolCallStatus,
    /// 用于对重试调用去重的键。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// checkpoint 里的一次审批。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRecord {
    /// 审批 ID。
    pub approval_id: String,
    /// 当前结果。
    pub outcome: ApprovalOutcome,
}

/// `run.started` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunStartedData {
    /// 服务该 run 的 provider。
    pub provider: String,
    /// 服务该 run 的模型。
    pub model: String,
}

/// `run.checkpoint` 的载荷；是崩溃恢复时重建 run 状态的完整快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCheckpointData {
    /// 本 checkpoint 之前已持久化的最大 seq。
    pub last_seq: u64,
    /// checkpoint 时刻的状态。
    pub status: RunStatus,
    /// 截至此刻的累计统计。
    pub budgets: Budgets,
    /// 该 run 至此的全部工具调用。
    pub tool_calls: Vec<ToolCallRecord>,
    /// 该 run 至此的全部审批决定。
    pub approvals: Vec<ApprovalRecord>,
    /// 最后一条已持久化的消息。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_id: Option<MessageId>,
}

/// `run.finished` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunFinishedData {
    /// 最终状态。
    pub status: RunStatus,
    /// 最后一个 turn 停止的原因。
    pub reason: TurnReason,
}

/// `turn.ended` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnEndedData {
    /// 该 turn 停止的原因。
    pub reason: TurnReason,
}

/// 携带单条消息的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageData {
    /// 消息本体。
    pub message: Message,
}

/// `assistant.message` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantMessageData {
    /// 消息本体。
    pub message: Message,
    /// 生成停止的原因。
    pub finish_reason: FinishReason,
}

/// `tool.call` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallData {
    /// 调用 ID，与 assistant 消息中的调用及其结果共用。
    pub call_id: CallId,
    /// 工具名。
    pub name: String,
    /// 原始 JSON 参数，保持模型输出的原样（不解析、不重排）。
    pub arguments: String,
}

/// `tool.result` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolResultData {
    /// 被应答的调用。
    pub call_id: CallId,
    /// 结果消息。
    pub message: Message,
    /// 工具失败时的稳定错误码。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

/// `hook.denied` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookDeniedData {
    /// 否决该调用的 hook 名。
    pub hook: String,
    /// 被否决的调用。
    pub call: CallId,
    /// 工具名。
    pub tool: String,
    /// 否决原因；hook 未给原因时为空串。
    pub reason: String,
}

/// `interceptor.applied` 的载荷。
///
/// 只记录谁在哪个拦截点改了哪些字段；字段值不落盘，避免把 prompt、工具输出
/// 或凭据写进日志。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterceptorAppliedData {
    /// 修改值的拦截器/插件 id。
    pub plugin_id: String,
    /// 拦截点：pre_step / before_request / tool_pre / tool_post 之一。
    pub point: String,
    /// 被修改的字段名，按稳定顺序排列；只记名字，不记值。
    pub fields: Vec<String>,
    /// 工具相关拦截点对应的调用；其他拦截点为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<CallId>,
    /// 工具名；仅工具相关拦截点有值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// `interceptor.denied` 的载荷。
///
/// 记录拒绝（或拦截器出错/panic 被显式转换）的决策码与原因摘要；不写完整
/// prompt、凭据或敏感工具输出。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterceptorDeniedData {
    /// 拒绝或出错的拦截器/插件 id。
    pub plugin_id: String,
    /// 拦截点：pre_step / before_request / tool_pre / tool_post 之一。
    pub point: String,
    /// 稳定决策码；拦截器错误/panic 时分别为 interceptor_error / interceptor_panicked。
    pub code: String,
    /// 原因摘要。
    pub message: String,
    /// 工具相关拦截点对应的调用；其他拦截点为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<CallId>,
    /// 工具名；仅工具相关拦截点有值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// `model.selected` 的载荷。
///
/// 只记 provider kind 与模型名；base_url 与凭据是部署细节，刻意不落盘
/// （本地 llama.cpp 的地址、代理地址都可能是隐私），需要时由配置与
/// `effective.provider` 现算，日志里不重复。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSelectedData {
    /// provider ID。
    pub provider: String,
    /// 模型 ID。
    pub model: String,
}

/// `workspace.cwd_changed` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CwdChangedData {
    /// 新的绝对工作目录。
    pub cwd: String,
}

/// `approval.requested` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRequestedData {
    /// 审批 ID，后续决定会用同一 ID 引用。
    pub approval_id: String,
    /// 需要审批的调用。
    pub tool_call_id: CallId,
    /// 工具名。
    pub tool_name: String,
    /// 为什么需要审批。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `approval.decided` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalDecidedData {
    /// 来自请求的审批 ID。
    pub approval_id: String,
    /// 最终决定。
    pub outcome: ApprovalOutcome,
}

/// `question.requested` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionRequestedData {
    /// 问题 ID，回答会用同一 ID 引用。
    pub question_id: String,
    /// 展示给用户的问题；不允许为空。
    #[serde(deserialize_with = "deserialize_question")]
    pub question: String,
    /// 供用户选择的选项；为空表示只能自由作答。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// 除选项外是否还接受自由作答。
    #[serde(default = "allow_custom_by_default")]
    pub allow_custom: bool,
    /// 提出问题的那次调用（若问题由工具发出）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<CallId>,
}

/// `question.answered` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionAnsweredData {
    /// 来自请求的问题 ID。
    pub question_id: String,
    /// 选中的选项或自由作答；无人作答时缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// 回答来源，或没有回答的原因。
    pub by: QuestionAnsweredBy,
}

/// 在反序列化边界拒绝空问题。
///
/// 放在这里而不是在业务层校验，是为了让任何写入路径都不可能产出空问题。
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

/// `allow_custom` 默认为 true：选项列表是提示而非牢笼。
fn allow_custom_by_default() -> bool {
    true
}

/// 所有问题 ID 共用的前缀。
const QUESTION_ID_PREFIX: &str = "qst_";

/// 生成新的 `qst_<16hex>` 问题 ID。
pub fn new_question_id() -> String {
    // 对随机 uuid 再做一次哈希，而不是直接用 uuid：这样 ID 与 session schema 里
    // 其他十六进制 ID 一样是 8 字节形状。
    let digest = sha2::Sha256::digest(uuid::Uuid::new_v4().as_bytes());
    format!("{}{}", QUESTION_ID_PREFIX, hex::encode(&digest[..8]))
}

/// 某次工具调用对应的确定性问题 ID。
///
/// 与 `approval_id_for` 同理用派生而非随机：同一份日志重放两次必须得到相同 ID，
/// 从而让重试或重放的调用能与它先前的问题去重。
pub fn question_id_for(call: &CallId) -> String {
    let digest = sha2::Sha256::digest(call.as_str().as_bytes());
    format!("{}{}", QUESTION_ID_PREFIX, hex::encode(&digest[..8]))
}

/// 判断 `value` 是否为 `qst_` 加恰好 16 位小写十六进制。
pub fn is_question_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix(QUESTION_ID_PREFIX) else {
        return false;
    };
    rest.len() == 16
        && rest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `message.replaced` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageReplacedData {
    /// 被重写的消息。
    pub message_id: MessageId,
    /// 替换后的内容。
    pub message: Message,
}

/// `compaction.done` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactionDoneData {
    /// 本次压缩的稳定 ID。
    pub compaction_id: String,
    /// 被它替换的消息，要求连续且互不重复。
    pub covers: Vec<MessageId>,
    /// 代替这些消息的摘要消息。
    pub message: Message,
}

/// `preset.selected` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetSelectedData {
    /// preset ID。
    pub preset: String,
    /// 生效方式，例如替换或扩展。
    pub mode: String,
    /// preset 定义的修订号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// 被它替换掉的 preset。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
}

/// `permission.policy` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionPolicyData {
    /// 策略名。
    pub policy: String,
}

/// `sandbox.mode` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxModeData {
    /// 沙箱模式名。
    pub mode: String,
}

/// `session.title` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TitleData {
    /// 新标题。
    pub title: String,
    /// 标题来源，例如 user 或 model。
    pub source: String,
}

/// `session.forked` 的载荷。
///
/// 记录在 **源** 会话上；被 fork 出的会话则把来历写在 header（`parent_id` +
/// `fork_at`）里，这样副本自身折叠出来的结果与它切下来的前缀完全一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionForkedData {
    /// 前缀被复制出来的源会话。
    pub from: String,
    /// 复制进新会话的最后一个事件序号（1-based）。
    pub at_event: u64,
    /// fork 产生的新会话。
    pub new_session: String,
}

/// `goal.changed` 中记录的目标。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalData {
    /// 目标 ID。
    pub goal_id: String,
    /// 完成该目标意味着什么。
    pub objective: String,
    /// 每次编辑递增。
    pub revision: u64,
    /// active、paused 或 done。
    pub status: String,
}

/// `goal.changed` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalChangedData {
    /// 目标；被清除时为 null。
    pub goal: Option<GoalData>,
    /// 已开始的自动续跑轮数。
    pub rounds_started: u32,
}

/// `plan.mode` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanModeData {
    /// 计划模式名。
    pub mode: String,
}

/// 一条 todo 条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoData {
    /// 条目文本。
    pub content: String,
    /// pending、in_progress 或 completed。
    pub status: String,
}

/// `todo.written` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TodoWrittenData {
    /// 整份列表，替换掉先前那份（不是增量）。
    pub todos: Vec<TodoData>,
}

/// 一个被交付给用户的文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverableData {
    /// 交给用户的路径。
    pub path: String,
    /// 可选的说明文字。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `deliverable.presented` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverablePresentedData {
    /// 交给用户的文件。
    pub files: Vec<DeliverableData>,
}

/// `workspace.changed` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceChangedData {
    /// 该 turn 触碰的文件，路径相对于仓库根。
    pub files: Vec<WorkspaceFileData>,
}

/// `workspace.changed` 里的单个文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFileData {
    /// 相对于仓库根的路径。
    pub path: String,
    /// added / modified / deleted / renamed / untracked 之一。
    pub status: String,
    /// 新增行数；git 未给出时为 0（0 不代表未改动）。
    pub additions: u64,
    /// 删除行数；git 未给出时为 0。
    pub deletions: u64,
}

/// `schedule.fired` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleFiredData {
    /// 触发的定时任务 ID。
    pub schedule: String,
    /// 该 run 的应触发时间，UTC epoch 秒（注意这里是秒，事件 ts 是毫秒）。
    pub scheduled_for: i64,
    /// 因应用未运行而跳过的触发次数。
    pub missed: u32,
}

/// `mcp.server` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerData {
    /// 来自 mcp.toml 的服务器名。
    pub server: String,
    /// starting / ready / failed / stopped 之一。
    pub state: String,
    /// 该状态对应的原因或 stderr 尾部；没有时缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
/// `task.state` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskStateData {
    /// 日志分配的稳定 task ID。
    pub task_id: String,
    /// pending / running / completed / failed / cancelled 之一。
    pub status: String,
    /// 面向人的任务标题。
    pub title: String,
    /// 任务当前负责人。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// 自由格式的进度说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `task.handoff` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskHandoffData {
    /// 被交接的任务。
    pub task_id: String,
    /// 交出任务的一方。
    pub from: String,
    /// 接手任务的一方。
    pub to: String,
    /// 随交接传递的可选上下文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `task.handoff.result` 的载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskHandoffResultData {
    /// 交接已结束的任务。
    pub task_id: String,
    /// 交出任务的一方。
    pub from: String,
    /// 接手任务的一方。
    pub to: String,
    /// 接手方是否接受该交接。
    pub ok: bool,
    /// 可选的原因或结果说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 不带载荷的事件使用的空载荷。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

/// 一个已记录事件，用 `type` 区分。
///
/// 变体顺序即 schema 顺序；新增事件类型必须同时给出 `type` 名与
/// [EventKind::correlation] 里所属的关联组，否则 [crate::envelope::Event::validate]
/// 会拒绝写入。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum EventKind {
    /// run 开始。
    #[serde(rename = "run.started")]
    RunStarted(RunStartedData),
    /// 可持久化的进度标记。
    #[serde(rename = "run.checkpoint")]
    RunCheckpoint(RunCheckpointData),
    /// run 结束。
    #[serde(rename = "run.finished")]
    RunFinished(RunFinishedData),
    /// turn 开始。
    #[serde(rename = "turn.started")]
    TurnStarted(Empty),
    /// turn 结束。
    #[serde(rename = "turn.ended")]
    TurnEnded(TurnEndedData),
    /// step 开始。
    #[serde(rename = "step.started")]
    StepStarted(Empty),
    /// step 结束。
    #[serde(rename = "step.ended")]
    StepEnded(Empty),
    /// 人类消息。
    #[serde(rename = "user.message")]
    UserMessage(MessageData),
    /// 系统提示词快照。
    #[serde(rename = "system.message")]
    SystemMessage(MessageData),
    /// harness 注入的能力说明。
    #[serde(rename = "developer.message")]
    DeveloperMessage(MessageData),
    /// 模型消息。
    #[serde(rename = "assistant.message")]
    AssistantMessage(AssistantMessageData),
    /// 请求调用工具。
    #[serde(rename = "tool.call")]
    ToolCall(ToolCallData),
    /// 工具返回。
    #[serde(rename = "tool.result")]
    ToolResult(ToolResultData),
    /// 策略 hook 否决了工具调用。
    #[serde(rename = "hook.denied")]
    HookDenied(HookDeniedData),
    /// 拦截器修改了循环的输入或结果。
    #[serde(rename = "interceptor.applied")]
    InterceptorApplied(InterceptorAppliedData),
    /// 拦截器拒绝（或出错）并短路。
    #[serde(rename = "interceptor.denied")]
    InterceptorDenied(InterceptorDeniedData),
    /// 请求审批。
    #[serde(rename = "approval.requested")]
    ApprovalRequested(ApprovalRequestedData),
    /// 审批已决定。
    #[serde(rename = "approval.decided")]
    ApprovalDecided(ApprovalDecidedData),
    /// 向用户提问。
    #[serde(rename = "question.requested")]
    QuestionRequested(QuestionRequestedData),
    /// 问题已作答，或确认无人能作答。
    #[serde(rename = "question.answered")]
    QuestionAnswered(QuestionAnsweredData),
    /// 当前模型变更。
    #[serde(rename = "model.selected")]
    ModelSelected(ModelSelectedData),
    /// 工作目录变更。
    #[serde(rename = "workspace.cwd_changed")]
    CwdChanged(CwdChangedData),
    /// 已记录的消息被就地重写。
    #[serde(rename = "message.replaced")]
    MessageReplaced(MessageReplacedData),
    /// 多条消息被折叠成摘要。
    #[serde(rename = "compaction.done")]
    CompactionDone(CompactionDoneData),
    /// 当前 preset 变更。
    #[serde(rename = "preset.selected")]
    PresetSelected(PresetSelectedData),
    /// 权限策略变更。
    #[serde(rename = "permission.policy")]
    PermissionPolicy(PermissionPolicyData),
    /// 沙箱模式变更。
    #[serde(rename = "sandbox.mode")]
    SandboxMode(SandboxModeData),
    /// 会话标题变更。
    #[serde(rename = "session.title")]
    SessionTitle(TitleData),
    /// 本会话被 fork 出一份副本。
    #[serde(rename = "session.forked")]
    SessionForked(SessionForkedData),
    /// 目标变更。
    #[serde(rename = "goal.changed")]
    GoalChanged(GoalChangedData),
    /// 计划模式变更。
    #[serde(rename = "plan.mode")]
    PlanMode(PlanModeData),
    /// todo 列表被重写。
    #[serde(rename = "todo.written")]
    TodoWritten(TodoWrittenData),
    /// 文件已交付。
    #[serde(rename = "deliverable.presented")]
    DeliverablePresented(DeliverablePresentedData),
    /// 该 turn 改动了工作区文件。
    #[serde(rename = "workspace.changed")]
    WorkspaceChanged(WorkspaceChangedData),
    /// 定时任务触发并启动了本会话。
    #[serde(rename = "schedule.fired")]
    ScheduleFired(ScheduleFiredData),
    /// MCP 服务器状态变更。
    #[serde(rename = "mcp.server")]
    McpServer(McpServerData),
    /// 记录 task 状态。
    #[serde(rename = "task.state")]
    TaskState(TaskStateData),
    /// task 交接。
    #[serde(rename = "task.handoff")]
    TaskHandoff(TaskHandoffData),
    /// task 交接结束。
    #[serde(rename = "task.handoff.result")]
    TaskHandoffResult(TaskHandoffResultData),
}

impl EventKind {
    /// 线上事件名。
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
            EventKind::InterceptorApplied(_) => "interceptor.applied",
            EventKind::InterceptorDenied(_) => "interceptor.denied",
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

    /// 该事件必须携带的关联 ID 组。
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
            | EventKind::InterceptorApplied(_)
            | EventKind::InterceptorDenied(_)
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

    /// 是否属于“不得出现在 step 内”的事件。
    pub fn is_run_scoped(&self) -> bool {
        matches!(self.correlation(), Correlation::RunOnly)
    }

    /// 是否必须携带 run ID。
    pub fn needs_run(&self) -> bool {
        !matches!(self.correlation(), Correlation::Free)
    }
}

/// 事件必须（或不得）携带哪些信封 ID。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Correlation {
    /// 必须带 run + trace；禁止带 turn 与 step。
    RunOnly,
    /// 必须带 run + turn + trace；禁止带 step。
    TurnOnly,
    /// run + turn + step + trace 全部必须带。
    StepOnly,
    /// 无必填、无禁止。
    Free,
}

#[cfg(test)]
mod tests {
    use super::*;

    // 空载荷事件也必须写出 \"data\":{}，读取方才能统一按 data 取值。
    #[test]
    fn empty_payload_events_serialize_with_data_object() {
        let event = EventKind::TurnStarted(Empty {});
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(json, r#"{"type":"turn.started","data":{}}"#);
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event);
    }

    // TurnReason 是内容标签（kind），与事件类型标签（type）互不干扰。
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

    // 三种 task 事件在线上往返后完全相等，且都属于 Free 关联组。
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

    // workspace.changed 与 schedule.fired 走同一条 Free 关联路径。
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

    // 可选字段缺省时整键省略，而不是写成 null。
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

    // 写侧的闭集契约：EventKind 严格拒绝未知 type，保证任何写入路径都产不出未知事件；
    // 读侧另有容错（reader 跳过未知事件并告警），两条契约各自都有测试。
    #[test]
    fn unknown_event_type_is_rejected() {
        let json = r#"{"type":"telepathy.fired","data":{}}"#;
        assert!(serde_json::from_str::<EventKind>(json).is_err());
    }

    // 关联分组是写入校验的基础，三组的代表性取值必须稳定。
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

    // 问答事件往返；\"by\" 用 snake_case，未作答时不写 answer 键。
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

    // 旧日志可能没有 options/allow_custom：缺省为“只能自由作答 + 允许自定义”。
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

    // 空问题在反序列化层就被拒，任何写入路径都产不出来。
    #[test]
    fn empty_question_is_rejected() {
        let json = r#"{"type":"question.requested","data":{"question_id":"qst_0123456789abcdef","question":""}}"#;
        assert!(serde_json::from_str::<EventKind>(json).is_err());
    }

    // 选项为空时省略该键，但 allow_custom 永远显式写出。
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

    // by 是闭集枚举，未知来源必须拒绝。
    #[test]
    fn question_answer_rejects_unknown_by() {
        let json = r#"{"type":"question.answered","data":{"question_id":"qst_0123456789abcdef","answer":"yes","by":"robot"}}"#;
        assert!(serde_json::from_str::<EventKind>(json).is_err());
    }

    // 随机 ID 各不相同，派生 ID 稳定；形状校验必须是严格的 16 位小写十六进制。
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

    // hook.denied 属于 step 关联组，且 reason 允许为空串。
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

    // hook 未给原因时用空串而不是 null，折叠侧无需判空。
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

    // 两条拦截审计事件在线上往返后完全相等，且都属于 step 关联组。
    #[test]
    fn interceptor_events_round_trip_and_are_step_scoped() {
        let call = CallId::new();
        let applied = EventKind::InterceptorApplied(InterceptorAppliedData {
            plugin_id: "redactor".to_string(),
            point: "tool_post".to_string(),
            fields: vec!["content".to_string(), "is_error".to_string()],
            call_id: Some(call.clone()),
            tool: Some("read_file".to_string()),
        });
        let json = serde_json::to_string(&applied).unwrap();
        let wire: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(wire["type"], "interceptor.applied");
        assert_eq!(wire["data"]["plugin_id"], "redactor");
        assert_eq!(wire["data"]["point"], "tool_post");
        assert_eq!(wire["data"]["fields"][0], "content");
        assert_eq!(wire["data"]["call_id"], call.as_str());
        assert_eq!(wire["data"]["tool"], "read_file");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, applied);
        assert_eq!(applied.name(), "interceptor.applied");
        assert_eq!(applied.correlation(), Correlation::StepOnly);

        let denied = EventKind::InterceptorDenied(InterceptorDeniedData {
            plugin_id: "policy".to_string(),
            point: "tool_pre".to_string(),
            code: "blocked_command".to_string(),
            message: "rm -rf is not allowed".to_string(),
            call_id: Some(call),
            tool: Some("shell".to_string()),
        });
        let json = serde_json::to_string(&denied).unwrap();
        let wire: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(wire["type"], "interceptor.denied");
        assert_eq!(wire["data"]["code"], "blocked_command");
        assert_eq!(wire["data"]["message"], "rm -rf is not allowed");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, denied);
        assert_eq!(denied.name(), "interceptor.denied");
        assert_eq!(denied.correlation(), Correlation::StepOnly);
    }

    // 非工具拦截点省略 call_id/tool 键，而不是写成 null。
    #[test]
    fn interceptor_applied_omits_absent_tool_fields() {
        let event = EventKind::InterceptorApplied(InterceptorAppliedData {
            plugin_id: "context".to_string(),
            point: "pre_step".to_string(),
            fields: vec!["messages".to_string()],
            call_id: None,
            tool: None,
        });
        let json = serde_json::to_string(&event).unwrap();
        assert!(!json.contains("call_id"), "{json}");
        assert!(!json.contains("\"tool\""), "{json}");
        let back: EventKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event);
    }

    // 载荷是闭集：多写一个未知字段必须被拒绝，避免审计事件悄悄带进任意隐私字段。
    #[test]
    fn interceptor_events_reject_unknown_fields() {
        let applied = r#"{"type":"interceptor.applied","data":{"plugin_id":"p","point":"pre_step","fields":["messages"],"prompt":"secret"}}"#;
        assert!(serde_json::from_str::<EventKind>(applied).is_err());
        let denied = r#"{"type":"interceptor.denied","data":{"plugin_id":"p","point":"tool_pre","code":"c","message":"m","output":"secret"}}"#;
        assert!(serde_json::from_str::<EventKind>(denied).is_err());
    }
}
