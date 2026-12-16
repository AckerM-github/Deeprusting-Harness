//! 运行时：把一次 agent 会话需要的所有能力，装配成一个都来自 kernel 的服务表。
//!
//! 能力由插件行声明：一行一个 id、一个 plugin 名字和可选配置。装配层按行序
//! 调用 runtime 工厂异步构建插件，再交给 kernel 按 requires / before / after
//! 排序并 apply。每一项能力都是一个 Plugin：
//!
//! - runtime-provider：提供 LlmService（provider 由候选注册表按 kind 构建，或由
//!   宿主直接注入）；
//! - runtime-tools：提供 ToolsService（收口共享工具表；基础工具、MCP 工具与
//!   委派工具分别由工具行、runtime-mcp、runtime-team 注册进同一张表）；
//! - runtime-approval：提供 ApprovalService（审批策略）；
//! - runtime-sandbox：提供 SandboxService（按后端与模式构造的沙箱）；
//! - runtime-asker：提供 AskerService（可缺省，缺失时无人可问）；
//! - runtime-compaction：提供 CompactionService（可缺省，缺失时关闭压缩）；
//! - runtime-prune：提供 PruneService（工具结果剪枝策略）；
//! - runtime-auto-title：提供 AutoTitleService（可缺省，缺失时关闭自动标题）；
//! - runtime-prompt：提供 PromptService（系统提示与每轮上下文）；
//! - runtime-session：提供 SessionService（会话打开、读取、折叠）；
//! - runtime-workspace：提供 WorkspaceService（每轮工作区快照/diff，可缺省）；
//! - runtime-schedule：提供 ScheduleService（任务表、到期判定与触发编排；不启动 ticker）；
//! - runtime-telemetry：提供 TelemetryService（遥测 + 调用方 observer 的 fanout）；
//! - runtime-ptc：提供 PtcService（PTC 执行器与 run_code 工具表；默认关闭）；
//! - runtime-agent：提供 AgentService（装配好的 AgentLoop，依赖上面四项能力）；
//! - runtime-team：提供 TeamService 并注册 subagent/team 委派工具（可缺省）；
//! - runtime-interceptors：提供 InterceptorService（循环内拦截链注册表；可缺省）；
//! - runtime-projection：提供 ProjectionService（结构化会话视图）；
//! - runtime-mcp：拥有 McpHost 连接与 McpService，并把 MCP 工具注册进共享
//!   工具宿主（可缺省；删行即没有 MCP 能力，无空服务兜底）。
//!
//! 会话服务是必需能力，遥测与 MCP 是可选的：删掉 runtime-telemetry 行仍能跑，
//! 删掉 runtime-session 行装配会报缺服务。
//!
//! 装配之所以是 async：MCP 的 stdio 传输在连接后仍会反复读写子进程，这些 I/O
//! 必须在最终调用工具的同一个 tokio 运行时上驱动，因此连接只能发生在调用方的
//! async 上下文里。
//!
//! 下游（headless）只依赖本 crate，不再直接依赖 session / telemetry /
//! projection / sandbox / llm；这里把它们的类型按需转导出，避免版本分裂。

mod config;
mod factory;
mod goal;
mod hooks;
mod host;
mod interceptor;
mod mcp;
mod plugin;
mod projection;
mod prompt;
mod runtime;
pub mod services;
mod session;
mod telemetry;
mod tz;
mod workspace;

pub use config::{
    ApprovalMode, OutputMode, RuntimeConfig, RuntimeError, SandboxBackend, APPROVAL_TIMEOUT,
};
// provider 的声明式选择与注册表；embedder 直接构造 spec 交给 runtime。
pub use drust_llm::{ProviderFactory, ProviderMetadata, ProviderRegistry, ProviderSpec};
// 内置 provider 候选的注册点在专门 crate 里：runtime 不硬编码具体厂商列表。
pub use drust_llm_catalog::default_provider_registry;
/// 子会话 hooks 工厂的类型别名，供 embedder 构造 RuntimeConfig 时使用。
pub use drust_team::HooksFactory;
pub use factory::{BuildEnv, FactoryRegistry, RuntimeFactory};
pub use goal::{GoalPlugin, GoalService, GOAL_PLUGIN_ID};
pub use hooks::{FanoutHooks, OutputHooks};
pub use host::{Host, HostServices, TurnContext};
pub use interceptor::{InterceptorPlugin, InterceptorService, INTERCEPTOR_PLUGIN_ID};
pub use mcp::{McpPlugin, McpRuntime, McpService};
pub use plugin::{
    AgentPlugin, AgentService, ApprovalPlugin, ApprovalService, AskerPlugin, AskerService,
    AutoTitlePlugin, AutoTitleService, CompactionPlugin, CompactionService, LlmService,
    ModelInfoService, ProjectionPlugin, PromptPlugin, PromptService, ProviderPlugin, PrunePlugin,
    PruneService, PtcPlugin, PtcService, SandboxPlugin, SandboxService, SchedulePlugin,
    SessionPlugin, TeamPlugin, TelemetryPlugin, ToolsPlugin, ToolsService, WorkspacePlugin,
    AGENT_PLUGIN_ID, APPROVAL_PLUGIN_ID, ASKER_PLUGIN_ID, AUTO_TITLE_PLUGIN_ID,
    COMPACTION_PLUGIN_ID, MCP_PLUGIN_ID, PROJECTION_PLUGIN_ID, PROMPT_PLUGIN_ID,
    PROVIDER_PLUGIN_ID, PRUNE_PLUGIN_ID, PTC_PLUGIN_ID, SANDBOX_PLUGIN_ID, SCHEDULE_PLUGIN_ID,
    SESSION_PLUGIN_ID, TEAM_PLUGIN_ID, TELEMETRY_PLUGIN_ID, TOOLS_PLUGIN_ID, WORKSPACE_PLUGIN_ID,
};
pub use projection::ProjectionService;
pub use prompt::DEFAULT_PERSONA;
pub use runtime::{assemble, Runtime};
pub use session::{
    FsSessionStore, MemorySessionStore, SessionBackend, SessionHandle, SessionService, SessionStore,
};
pub use telemetry::{SubagentHooksService, TelemetryHooks, TelemetryService};
pub use workspace::{WorkspaceService, WorkspaceWatch};

// 依赖 crate 的统一出口：headless 等下游只依赖本 crate，就能拿到这些类型。
pub use drust_core;
pub use drust_llm;
pub use drust_projection;
pub use drust_ptc;
pub use drust_sandbox;
pub use drust_schedule;
pub use drust_session;
pub use drust_team;
pub use drust_telemetry;
pub use drust_tools;
