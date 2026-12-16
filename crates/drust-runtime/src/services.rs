//! runtime 能力插件的类型化服务契约常量。
//!
//! 每个 `runtime-*` 行通过对应插件的 `Plugin::provides` 暴露这里的某个
//! [`ServiceKey`]；消费方在 `requires`/`optional_requires` 中引用同一常量。
//! 关键不变量：key 的身份是 [`drust_kernel::ServiceKey`] 里的 `TypeId`，字符串
//! 名字只用于诊断/报告；`ToolHost` 的 key 由 `drust-presets` 提供（工具行共用）。

use drust_kernel::ServiceKey;
use drust_schedule::ScheduleService;
use drust_team::TeamService;

use crate::goal::GoalService;
use crate::interceptor::InterceptorService;
use crate::mcp::McpService;
use crate::plugin::ModelInfoService;
use crate::plugin::{
    AgentService, ApprovalService, AskerService, AutoTitleService, CompactionService, LlmService,
    PromptService, PruneService, PtcService, SandboxService, ToolsService,
};
use crate::projection::ProjectionService;
use crate::session::{SessionHandle, SessionService};
use crate::telemetry::{SubagentHooksService, TelemetryService};
use crate::workspace::WorkspaceService;

/// provider 服务（模型调用入口）。
pub const LLM_SERVICE: ServiceKey = ServiceKey::of::<LlmService>("LlmService");
/// 工具能力服务（共享工具表句柄）。
pub const TOOLS_SERVICE: ServiceKey = ServiceKey::of::<ToolsService>("ToolsService");
/// 审批策略服务。
pub const APPROVAL_SERVICE: ServiceKey = ServiceKey::of::<ApprovalService>("ApprovalService");
/// 沙箱服务。
pub const SANDBOX_SERVICE: ServiceKey = ServiceKey::of::<SandboxService>("SandboxService");
/// 提问通道服务。
pub const ASKER_SERVICE: ServiceKey = ServiceKey::of::<AskerService>("AskerService");
/// 上下文压缩策略服务。
pub const COMPACTION_SERVICE: ServiceKey = ServiceKey::of::<CompactionService>("CompactionService");
/// 工具结果剪枝策略服务。
pub const PRUNE_SERVICE: ServiceKey = ServiceKey::of::<PruneService>("PruneService");
/// 自动标题策略服务。
pub const AUTO_TITLE_SERVICE: ServiceKey = ServiceKey::of::<AutoTitleService>("AutoTitleService");
/// 提示词服务。
pub const PROMPT_SERVICE: ServiceKey = ServiceKey::of::<PromptService>("PromptService");
/// 会话服务。
pub const SESSION_SERVICE: ServiceKey = ServiceKey::of::<SessionService>("SessionService");
/// 工作区快照/差异服务。
pub const WORKSPACE_SERVICE: ServiceKey = ServiceKey::of::<WorkspaceService>("WorkspaceService");
/// 遥测服务。
pub const TELEMETRY_SERVICE: ServiceKey = ServiceKey::of::<TelemetryService>("TelemetryService");
/// 投影服务。
pub const PROJECTION_SERVICE: ServiceKey = ServiceKey::of::<ProjectionService>("ProjectionService");
/// MCP 服务。
pub const MCP_SERVICE: ServiceKey = ServiceKey::of::<McpService>("McpService");
/// 团队/子代理服务。
pub const TEAM_SERVICE: ServiceKey = ServiceKey::of::<TeamService>("TeamService");
/// 目标驱动服务。
pub const GOAL_SERVICE: ServiceKey = ServiceKey::of::<GoalService>("GoalService");
/// PTC 执行器服务。
pub const PTC_SERVICE: ServiceKey = ServiceKey::of::<PtcService>("PtcService");
/// 调度服务。
pub const SCHEDULE_SERVICE: ServiceKey = ServiceKey::of::<ScheduleService>("ScheduleService");
/// 循环内拦截链服务。
pub const INTERCEPTOR_SERVICE: ServiceKey =
    ServiceKey::of::<InterceptorService>("InterceptorService");
/// Agent 循环服务。
pub const AGENT_SERVICE: ServiceKey = ServiceKey::of::<AgentService>("AgentService");
/// provider 的模型元信息服务（provider 标签 + 模型名，不含密钥/端点）。
pub const MODEL_INFO_SERVICE: ServiceKey = ServiceKey::of::<ModelInfoService>("ModelInfoService");
/// 当前会话句柄服务（session_id + 一次性 writer 槽）。
pub const SESSION_HANDLE_SERVICE: ServiceKey = ServiceKey::of::<SessionHandle>("SessionHandle");
/// 子会话 hooks 工厂服务（由 telemetry 行提供，宿主注入优先）。
pub const SUBAGENT_HOOKS_SERVICE: ServiceKey =
    ServiceKey::of::<SubagentHooksService>("SubagentHooksService");
