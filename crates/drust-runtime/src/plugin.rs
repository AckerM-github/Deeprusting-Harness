//! 能力插件：provider / tools / PTC / 团队 / 审批 / 沙箱 / 提问 / 压缩 / 剪枝 /
//! 自动标题 / prompt / session / workspace / schedule / telemetry / projection / agent。
//!
//! 每个插件在构造时完成自己的准备工作（可能失败），在 `Plugin::apply` 里只
//! 做一件事：把准备好的结果放进 kernel 服务表。这样 `apply` 永远不会失败，
//! 错误都带着上下文在装配阶段返回。

use std::sync::Arc;
use std::time::Duration;

use drust_agent::{
    Agent, AgentFactory, AgentSpec, ApprovalPolicy, BudgetLimits, CompactionPolicy, EventBus,
    InterceptorRegistry, PrunePolicy, RunHooks, SharedQuestionAsker, TitlePolicy, ToolExecutor,
};
use drust_core::SessionId;
use drust_kernel::{Ctx, Plugin, ServiceKey};
use drust_llm::{LlmProvider, ProviderRegistry, ProviderSpec};
use drust_plugin_schema::runtime_row_schema;
use drust_presets::{ToolHost, TOOL_HOST_SERVICE};
use drust_ptc::{CodeRunner, PtcExecutor, RunCodeTool};
use drust_sandbox::{Sandbox, SandboxMode};
use drust_schedule::ScheduleService;
use drust_team::{ParentInfo, SubagentHost, TeamService};
use drust_tools::Registry;
use serde_json::Value;

use crate::config::SandboxBackend;
use crate::config::{RuntimeConfig, RuntimeError};
use crate::interceptor::InterceptorService;
use crate::projection::ProjectionService;
use crate::prompt;
use crate::services::{
    AGENT_SERVICE, APPROVAL_SERVICE, ASKER_SERVICE, AUTO_TITLE_SERVICE, COMPACTION_SERVICE,
    INTERCEPTOR_SERVICE, LLM_SERVICE, MCP_SERVICE, MODEL_INFO_SERVICE, PROJECTION_SERVICE,
    PROMPT_SERVICE, PRUNE_SERVICE, PTC_SERVICE, SANDBOX_SERVICE, SCHEDULE_SERVICE,
    SESSION_HANDLE_SERVICE, SESSION_SERVICE, SUBAGENT_HOOKS_SERVICE, TEAM_SERVICE,
    TELEMETRY_SERVICE, TOOLS_SERVICE, WORKSPACE_SERVICE,
};
use crate::session::{
    FsSessionStore, MemorySessionStore, SessionBackend, SessionHandle, SessionService, SessionStore,
};
use crate::telemetry::{self, SubagentHooksService, TelemetryService};
use crate::workspace::WorkspaceService;

/// provider 插件的 id。
pub const PROVIDER_PLUGIN_ID: &str = "runtime-provider";
/// agent 插件的 id。
pub const AGENT_PLUGIN_ID: &str = "runtime-agent";
/// 团队/子代理插件的 id。
pub const TEAM_PLUGIN_ID: &str = "runtime-team";
/// 工具插件的 id。
pub const TOOLS_PLUGIN_ID: &str = "runtime-tools";
/// 审批插件的 id。
pub const APPROVAL_PLUGIN_ID: &str = "runtime-approval";
/// 沙箱插件的 id。
pub const SANDBOX_PLUGIN_ID: &str = "runtime-sandbox";
/// 提问插件的 id。
pub const ASKER_PLUGIN_ID: &str = "runtime-asker";
/// 压缩插件的 id。
pub const COMPACTION_PLUGIN_ID: &str = "runtime-compaction";
/// 剪枝插件的 id。
pub const PRUNE_PLUGIN_ID: &str = "runtime-prune";
/// 自动标题插件的 id。
pub const AUTO_TITLE_PLUGIN_ID: &str = "runtime-auto-title";
/// 合并后的上下文策略插件 id：一个插件提供 asker/compaction/prune/auto-title 四个服务。
pub const POLICY_PLUGIN_ID: &str = "runtime-policy";
/// 提示词插件的 id。
pub const PROMPT_PLUGIN_ID: &str = "runtime-prompt";
/// 会话插件的 id。
pub const SESSION_PLUGIN_ID: &str = "runtime-session";
/// 工作区插件的 id。
pub const WORKSPACE_PLUGIN_ID: &str = "runtime-workspace";
/// 遥测插件的 id。
pub const TELEMETRY_PLUGIN_ID: &str = "runtime-telemetry";
/// 投影插件的 id。
pub const PROJECTION_PLUGIN_ID: &str = "runtime-projection";
/// MCP host 插件的 id。
pub const MCP_PLUGIN_ID: &str = "runtime-mcp";
/// PTC 执行器插件的 id。
pub const PTC_PLUGIN_ID: &str = "runtime-ptc";
/// 调度插件的 id。
pub const SCHEDULE_PLUGIN_ID: &str = "runtime-schedule";

/// 取 runtime 行在共享 schema 目录里的配置 schema。
///
/// 所有静态 runtime 插件都从这里暴露 schema，插件页清单（drust-presets）读的是
/// 同一份目录；未登记的 runtime 行在装配期会被显式拒绝，而不是拿到 None。
fn row_schema(plugin: &'static str) -> Option<Value> {
    runtime_row_schema(plugin)
}

/// 类型化服务：当前 provider。
#[derive(Clone)]
pub struct LlmService(
    /// 已构造好的 provider。
    pub Arc<dyn LlmProvider>,
);

/// 类型化服务：当前 provider 的模型元信息（不含 api_key / base_url）。
///
/// 由 `runtime-provider` 与 [`LlmService`] 一起提供；会话 header、
/// `model.selected`、agent/team/telemetry 都从这里取有效 provider 标签与模型名，
/// 不再依赖宿主在装配前改写 `RuntimeConfig.model`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelInfoService {
    /// 用于诊断与 `model.selected` 的 provider 标签（候选 kind 或注入实例名）。
    pub provider_label: String,
    /// 生效的模型名。
    pub model: String,
}

impl ModelInfoService {
    /// 构造模型元信息。
    pub fn new(provider_label: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider_label: provider_label.into(),
            model: model.into(),
        }
    }
}

/// 类型化服务：装配好的 agent 循环。
///
/// 循环本身由 runtime-agent 行提供；headless 等宿主只拿到它并调用 run/resume，
/// 不再自己构造循环或拼接能力参数。
#[derive(Clone)]
pub struct AgentService(
    /// 循环本体；一次装配只有一个，可被多次 run/resume 调用。
    pub Arc<dyn Agent>,
);

/// 类型化服务：共享工具宿主。
///
/// 服务持有的是可变的共享表，工具行、MCP、团队插件都在同一张表上注册；最终
/// 快照由 `Runtime` 或消费方在装配结束后取。这样多个能力插件可以分阶段往同一张
/// 表里加工具，而不必重造第二层工具 sub-kernel。
#[derive(Clone, Debug)]
pub struct ToolsService(
    /// 共享工具宿主。
    pub ToolHost,
);

impl ToolsService {
    /// 取当前工具表的快照。
    pub fn registry(&self) -> Registry {
        self.0.registry().clone()
    }
}

/// 类型化服务：PTC 执行器与模型可见的 `run_code` 工具表。
///
/// `runtime-ptc` 行存在但关闭时 `executor` 为 `None`、`tools` 为空表；这表示
/// 「显式关闭」而不是缺失该行。行被删除时整个服务不存在，两者都让 agent 走
/// 普通工具执行。
#[derive(Clone)]
pub struct PtcService {
    /// 已装配的执行器；`None` 表示关闭。
    pub executor: Option<Arc<PtcExecutor>>,
    /// 只含 `run_code` 的工具表；关闭时为空表。
    pub tools: Registry,
}

impl PtcService {
    /// 是否启用（是否持有执行器）。
    pub fn enabled(&self) -> bool {
        self.executor.is_some()
    }
}

/// 类型化服务：审批策略。
#[derive(Clone)]
pub struct ApprovalService {
    /// 可执行的审批策略。
    pub policy: ApprovalPolicy,
}

/// 类型化服务：sandbox 后端；`None` 表示完全放行。
#[derive(Clone)]
pub struct SandboxService {
    /// 已按模式与后端构造好的沙箱。
    pub sandbox: Option<Arc<dyn Sandbox>>,
}

/// 类型化服务：向用户提问的通道；`None` 表示无人可问（fail-closed）。
#[derive(Clone)]
pub struct AskerService {
    /// 提问通道。
    pub asker: Option<SharedQuestionAsker>,
}

/// 类型化服务：上下文压缩策略；`None` 表示关闭。
#[derive(Clone)]
pub struct CompactionService {
    /// 压缩策略。
    pub policy: Option<CompactionPolicy>,
}

/// 类型化服务：工具结果剪枝策略。
#[derive(Clone)]
pub struct PruneService {
    /// 剪枝策略。
    pub policy: PrunePolicy,
}

/// 类型化服务：自动标题策略；`None` 表示关闭。
#[derive(Clone)]
pub struct AutoTitleService {
    /// 自动标题策略。
    pub policy: Option<TitlePolicy>,
}

/// 类型化服务：提示词。
#[derive(Clone, Debug)]
pub struct PromptService {
    /// 系统提示；`None` 表示不带系统提示。
    pub system: Option<String>,
    /// 每轮附加上下文。
    pub turn_context: Option<String>,
}

/// provider 插件：provider 由候选注册表按 kind 构建或由宿主注入，这里只负责
/// 放进服务表，并把该 kind 的配置 schema 挂到插件上供宿主查看。
pub struct ProviderPlugin {
    provider: Arc<dyn LlmProvider>,
    model_info: ModelInfoService,
    /// 选中 provider 的 runtime-provider 行配置 schema；未从候选工厂构建时为 None。
    schema: Option<Value>,
}

impl ProviderPlugin {
    /// 用已构造好的 provider 创建插件。
    pub fn new(provider: Arc<dyn LlmProvider>, model_info: ModelInfoService) -> Self {
        Self {
            provider,
            model_info,
            schema: None,
        }
    }

    /// 附带该 provider 候选工厂声明的配置 schema。
    pub fn with_schema(mut self, schema: Option<Value>) -> Self {
        self.schema = schema;
        self
    }

    /// 从声明式 spec 构造：选哪种 wire 由注册表决定，插件本身只持有结果。
    ///
    /// schema 同样来自命中的候选工厂，所以新增 provider 只需注册候选，不用改
    /// 这里的装配代码。
    ///
    /// # Errors
    ///
    /// kind 未注册或 factory 构建失败时返回 [RuntimeError::Provider]。
    pub fn from_spec(
        spec: &ProviderSpec,
        registry: &ProviderRegistry,
    ) -> Result<Self, RuntimeError> {
        let provider = registry.build(spec).map_err(RuntimeError::Provider)?;
        let schema = registry
            .describe(&spec.kind)
            .map(|metadata| metadata.config_schema);
        Ok(Self::new(
            provider,
            ModelInfoService::new(spec.kind.clone(), spec.model.clone()),
        )
        .with_schema(schema))
    }
}

impl Plugin for ProviderPlugin {
    fn id(&self) -> &'static str {
        PROVIDER_PLUGIN_ID
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[LLM_SERVICE, MODEL_INFO_SERVICE]
    }

    fn schema(&self) -> Option<Value> {
        // 从候选工厂构建时用候选声明的 schema（含 const kind）；注入实例没有 spec，
        // 用共享目录里的 provider 行 schema 兜底，保证这一行始终可被插件页编辑。
        self.schema
            .clone()
            .or_else(|| row_schema(PROVIDER_PLUGIN_ID))
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(LlmService(self.provider.clone()))?;
        ctx.provide(self.model_info.clone())?;
        Ok(())
    }
}

/// 工具插件：把共享工具宿主收口成 [ToolsService]。
///
/// 三类工具各有归属：基础工具由工具行注册、MCP 工具由 runtime-mcp 注册、委派
/// 工具由 runtime-team 注册，全部写进同一张 [ToolHost]。本插件不拥有任何工具，
/// 只把共享宿主作为 [ToolsService] 交给后续插件；MCP 的连接与工具收集归
/// runtime-mcp 行。
pub struct ToolsPlugin;

impl Plugin for ToolsPlugin {
    fn id(&self) -> &'static str {
        TOOLS_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(TOOLS_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[TOOLS_SERVICE]
    }

    fn requires(&self) -> &'static [ServiceKey] {
        &[TOOL_HOST_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        let host = ctx.require::<ToolHost>()?;
        ctx.provide(ToolsService((*host).clone()))?;
        Ok(())
    }
}

/// 团队插件：按配置把子代理/团队工具注册进共享工具表，并提供 [TeamService]。
///
/// 是否启用、是否异步来自 [RuntimeConfig]；`subagents = false` 时本插件不提供
/// 服务也不注册工具（runtime.team 为 None）。服务和它的缓存归本次装配所有，
/// 除非宿主通过 [RuntimeConfig::team_service] 注入同一会话的既有服务。
pub struct TeamPlugin {
    config: RuntimeConfig,
    hooks: Option<drust_team::HooksFactory>,
}

impl TeamPlugin {
    /// 准备团队插件；provider、模型信息与会话句柄都在 `apply` 时从服务表读取。
    pub fn build(config: &RuntimeConfig, hooks: Option<drust_team::HooksFactory>) -> Self {
        Self {
            config: config.clone(),
            hooks,
        }
    }
}

impl Plugin for TeamPlugin {
    fn id(&self) -> &'static str {
        TEAM_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(TEAM_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        // 条件提供必须与 apply 一致：subagents=false 时 apply 提前返回、不提供
        // TeamService，契约里也不能声明它，否则构建期实际/声明比对会失败。
        if self.config.subagents {
            &[TEAM_SERVICE]
        } else {
            &[]
        }
    }

    fn requires(&self) -> &'static [ServiceKey] {
        &[
            LLM_SERVICE,
            MODEL_INFO_SERVICE,
            SESSION_HANDLE_SERVICE,
            TOOLS_SERVICE,
            APPROVAL_SERVICE,
            SANDBOX_SERVICE,
        ]
    }

    fn optional_requires(&self) -> &'static [ServiceKey] {
        // MCP 工具必须先进入共享工具宿主，子代理 host 才能取到完整工具快照；
        // 删掉 runtime-mcp 行时只是少一组工具，不阻塞团队能力。
        &[MCP_SERVICE, INTERCEPTOR_SERVICE, SUBAGENT_HOOKS_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        if !self.config.subagents {
            return Ok(());
        }
        let session_handle = ctx.require::<SessionHandle>()?;
        let session_id = SessionId::parse(session_handle.session_id())
            .map_err(|error| apply_error(TEAM_PLUGIN_ID, error))?;
        let parent = ParentInfo {
            session_id,
            depth: 0,
            cwd: self.config.cwd.clone(),
        };
        let provider = ctx.require::<LlmService>()?.0.clone();
        let model_info = ctx.require::<ModelInfoService>()?;
        let host = ctx.require::<ToolHost>()?;
        let tools_service = ctx.require::<ToolsService>()?;
        let approval = ctx.require::<ApprovalService>()?.policy.clone();
        let sandbox = ctx.require::<SandboxService>()?.sandbox.clone();
        let service = match &self.config.team_service {
            Some(service) => service.clone(),
            None => {
                // 子代理 host 在团队工具注册之前取快照，所以子 agent 不能再派生子代理。
                let mut host = SubagentHost::new(
                    provider,
                    model_info.model.clone(),
                    tools_service.registry(),
                    self.config.sessions_dir(),
                )
                // 子代理与主循环共用同一个实现工厂：替换循环是编译期选项，不能只换一半。
                .with_agent_factory(self.config.agent_factory())
                .with_max_depth(2)
                // 子 agent 必须和父 agent 一样受沙箱与审批约束，否则可以用委派绕过。
                .with_approval(approval);
                if let Some(sandbox) = sandbox {
                    host = host.with_sandbox(sandbox);
                }
                let hooks = ctx
                    .get::<SubagentHooksService>()
                    .map(|service| service.hooks())
                    .or_else(|| self.hooks.clone());
                if let Some(factory) = hooks {
                    // 每个子会话单独建 hooks：它自带 session_id 与单轮状态，不能共用。
                    host = host.with_hooks_factory(factory);
                }
                if let Some(bus) = self.config.event_bus.clone() {
                    // 子 agent 默认继承父总线：策略 hook 不该靠委派绕过。
                    host = host.with_event_bus(bus);
                }
                // 子代理继承父会话的拦截链：策略/脱敏拦截不能靠委派绕过。
                let interceptors = ctx
                    .get::<InterceptorService>()
                    .map(|service| Arc::clone(service.registry()))
                    .or_else(|| self.config.interceptors.clone());
                if let Some(registry) = interceptors {
                    host = host.with_interceptors(registry);
                }
                TeamService::new(Arc::new(host), parent)
            }
        };
        let tools = if self.config.async_agents {
            service.async_tools(self.config.subagent_progress.clone())
        } else {
            service.sync_tools()
        };
        for tool in tools {
            host.registry()
                .register(tool)
                .map_err(|source| apply_error(TEAM_PLUGIN_ID, source))?;
        }
        ctx.provide(service)?;
        Ok(())
    }
}

// 把收口阶段的工具/团队/MCP 装配错误统一包成带插件 id 的 Apply 失败。
pub(crate) fn apply_error(
    plugin: &'static str,
    error: impl std::fmt::Display,
) -> drust_kernel::KernelError {
    drust_kernel::KernelError::Apply {
        id: plugin.to_string(),
        source: Box::new(ApplySource(error.to_string())),
    }
}

#[derive(Debug)]
struct ApplySource(String);

impl std::fmt::Display for ApplySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ApplySource {}

/// PTC 插件：按 `runtime-ptc` 行的配置装配 [`PtcExecutor`] 与模型可见的
/// `run_code` 工具表，作为 [`PtcService`] 提供给 `runtime-agent`。
///
/// 行关闭（默认）时只提供 `executor = None` 的服务：不构造 CodeRunner、不探测
/// 本机 node、不注册任何额外工具。行缺失时整个服务不存在，`runtime-agent` 的
/// 可选依赖会把它记进构建报告并照常走普通工具执行（见 [`AgentPlugin`]）。
///
/// 执行器在装配期对共享工具表取快照（含 MCP 与团队工具）；程序里的工具调用经
/// 该快照执行，仍受外层审批与沙箱约束。
pub struct PtcPlugin {
    /// 启用时选好的 CodeRunner；`None` 表示行关闭。
    runner: Option<Arc<dyn CodeRunner>>,
    /// 单段 `run_code` 程序的时限。
    timeout: Duration,
}

impl PtcPlugin {
    /// 用工厂阶段选好的后端与时限创建插件；`runner = None` 表示关闭。
    pub fn new(runner: Option<Arc<dyn CodeRunner>>, timeout: Duration) -> Self {
        Self { runner, timeout }
    }
}

impl Plugin for PtcPlugin {
    fn id(&self) -> &'static str {
        PTC_PLUGIN_ID
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[PTC_SERVICE]
    }

    fn requires(&self) -> &'static [ServiceKey] {
        &[TOOLS_SERVICE]
    }

    fn optional_requires(&self) -> &'static [ServiceKey] {
        // 团队工具由 runtime-team 注册、MCP 工具由 runtime-mcp 注册；执行器在
        // apply 时对共享工具表取快照，先于它们应用会漏掉这两类工具。
        &[TEAM_SERVICE, MCP_SERVICE]
    }

    fn schema(&self) -> Option<Value> {
        row_schema(PTC_PLUGIN_ID)
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        let Some(runner) = self.runner.clone() else {
            // 显式关闭：提供空服务而不是不提供，agent 用 executor None 判定关闭。
            ctx.provide(PtcService {
                executor: None,
                tools: Registry::new(),
            })?;
            return Ok(());
        };
        // 程序里的工具调用经共享工具表快照执行，因此放行集是装配期的全部工具。
        let tools = ctx.require::<ToolsService>()?.registry();
        let executor =
            Arc::new(PtcExecutor::new(runner, tools, self.timeout).allow_all_registered());
        // 模型只看到 run_code；它的规格与审批声明复用 drust-ptc 的工具定义，与
        // `tool-run-code` 工具行是同一份，避免两处漂移。
        let mut visible = Registry::new();
        visible
            .register(Arc::new(RunCodeTool::new()))
            .map_err(|source| apply_error(PTC_PLUGIN_ID, source))?;
        ctx.provide(PtcService {
            executor: Some(executor),
            tools: visible,
        })?;
        Ok(())
    }
}

/// 审批插件：把声明式审批档位放进服务表。
pub struct ApprovalPlugin {
    service: ApprovalService,
}

impl ApprovalPlugin {
    /// 用已构造好的审批服务创建插件。
    pub fn new(service: ApprovalService) -> Self {
        Self { service }
    }
}

impl Plugin for ApprovalPlugin {
    fn id(&self) -> &'static str {
        APPROVAL_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(APPROVAL_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[APPROVAL_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}

/// 沙箱插件：把按后端选好的沙箱放进服务表。
pub struct SandboxPlugin {
    service: SandboxService,
}

impl SandboxPlugin {
    /// 用已构造好的沙箱服务创建插件。
    pub fn new(service: SandboxService) -> Self {
        Self { service }
    }
}

impl Plugin for SandboxPlugin {
    fn id(&self) -> &'static str {
        SANDBOX_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(SANDBOX_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[SANDBOX_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}

/// 提问插件：把提问通道放进服务表。
pub struct AskerPlugin {
    service: AskerService,
}

impl AskerPlugin {
    /// 用已构造好的提问服务创建插件。
    pub fn new(service: AskerService) -> Self {
        Self { service }
    }
}

impl Plugin for AskerPlugin {
    fn id(&self) -> &'static str {
        ASKER_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(ASKER_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[ASKER_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}

/// 压缩插件：把压缩策略放进服务表。
pub struct CompactionPlugin {
    service: CompactionService,
}

impl CompactionPlugin {
    /// 用已构造好的压缩服务创建插件。
    pub fn new(service: CompactionService) -> Self {
        Self { service }
    }
}

impl Plugin for CompactionPlugin {
    fn id(&self) -> &'static str {
        COMPACTION_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(COMPACTION_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[COMPACTION_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}

/// 剪枝插件：把工具结果剪枝策略放进服务表。
pub struct PrunePlugin {
    service: PruneService,
}

impl PrunePlugin {
    /// 用已构造好的剪枝服务创建插件。
    pub fn new(service: PruneService) -> Self {
        Self { service }
    }
}

impl Plugin for PrunePlugin {
    fn id(&self) -> &'static str {
        PRUNE_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(PRUNE_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[PRUNE_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}

/// 自动标题插件：把标题策略放进服务表。
pub struct AutoTitlePlugin {
    service: AutoTitleService,
}

impl AutoTitlePlugin {
    /// 用已构造好的标题服务创建插件。
    pub fn new(service: AutoTitleService) -> Self {
        Self { service }
    }
}

impl Plugin for AutoTitlePlugin {
    fn id(&self) -> &'static str {
        AUTO_TITLE_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(AUTO_TITLE_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[AUTO_TITLE_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}

/// 合并的上下文策略插件（asker / compaction / prune / auto-title）：一插件多服务。
///
/// 各字段为 `Some` 表示该能力启用；`None` 时 `apply` 不 provide 对应服务，消费者
/// 按原降级/缺失语义处理。默认全部启用，行配置可用布尔开关单独停用。
pub struct PolicyPlugin {
    asker: Option<AskerService>,
    compaction: Option<CompactionService>,
    prune: Option<PruneService>,
    auto_title: Option<AutoTitleService>,
}

impl PolicyPlugin {
    /// 用四个可选服务构造合并策略插件。
    pub fn new(
        asker: Option<AskerService>,
        compaction: Option<CompactionService>,
        prune: Option<PruneService>,
        auto_title: Option<AutoTitleService>,
    ) -> Self {
        Self {
            asker,
            compaction,
            prune,
            auto_title,
        }
    }
}

impl Plugin for PolicyPlugin {
    fn id(&self) -> &'static str {
        POLICY_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(POLICY_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        // 条件提供必须如实反映在契约里：prune=false 时 kernel 才能按旧语义报
        // UnknownRequirement，而不是等 runtime-agent apply 才发现服务缺失。
        let mask = u8::from(self.asker.is_some())
            | (u8::from(self.compaction.is_some()) << 1)
            | (u8::from(self.prune.is_some()) << 2)
            | (u8::from(self.auto_title.is_some()) << 3);
        match mask {
            0 => &[],
            1 => &[ASKER_SERVICE],
            2 => &[COMPACTION_SERVICE],
            3 => &[ASKER_SERVICE, COMPACTION_SERVICE],
            4 => &[PRUNE_SERVICE],
            5 => &[ASKER_SERVICE, PRUNE_SERVICE],
            6 => &[COMPACTION_SERVICE, PRUNE_SERVICE],
            7 => &[ASKER_SERVICE, COMPACTION_SERVICE, PRUNE_SERVICE],
            8 => &[AUTO_TITLE_SERVICE],
            9 => &[ASKER_SERVICE, AUTO_TITLE_SERVICE],
            10 => &[COMPACTION_SERVICE, AUTO_TITLE_SERVICE],
            11 => &[ASKER_SERVICE, COMPACTION_SERVICE, AUTO_TITLE_SERVICE],
            12 => &[PRUNE_SERVICE, AUTO_TITLE_SERVICE],
            13 => &[ASKER_SERVICE, PRUNE_SERVICE, AUTO_TITLE_SERVICE],
            14 => &[COMPACTION_SERVICE, PRUNE_SERVICE, AUTO_TITLE_SERVICE],
            _ => &[
                ASKER_SERVICE,
                COMPACTION_SERVICE,
                PRUNE_SERVICE,
                AUTO_TITLE_SERVICE,
            ],
        }
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        if let Some(service) = &self.asker {
            ctx.provide(service.clone())?;
        }
        if let Some(service) = &self.compaction {
            ctx.provide(service.clone())?;
        }
        if let Some(service) = &self.prune {
            ctx.provide(service.clone())?;
        }
        if let Some(service) = &self.auto_title {
            ctx.provide(service.clone())?;
        }
        Ok(())
    }
}

/// 工作区插件：把轮级快照/差异服务放进服务表。
///
/// 开关来自 runtime-workspace 行的配置与 `RuntimeConfig::workspace_diff`；行被
/// 删掉时没有 `WorkspaceService`，宿主据此降级为不产生 `workspace.changed` 事件。
pub struct WorkspacePlugin {
    service: WorkspaceService,
}

impl WorkspacePlugin {
    /// 用已构造好的工作区服务创建插件。
    pub fn new(service: WorkspaceService) -> Self {
        Self { service }
    }
}

impl Plugin for WorkspacePlugin {
    fn id(&self) -> &'static str {
        WORKSPACE_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(WORKSPACE_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[WORKSPACE_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}

/// 计划模式追加到系统提示词末尾的说明。
const PLAN_PROMPT: &str = "当前处于计划模式（只读）：可以读文件、搜索、更新待办并给出计划，但不能修改文件或执行命令。计划完成后调用 exit_plan_mode 退出计划模式，再开始执行。";

/// 提示词插件：系统提示与每轮上下文。
pub struct PromptPlugin {
    prompt: PromptService,
}

impl PromptPlugin {
    /// 按配置准备提示词；`None` 时用默认人格与默认上下文补齐。
    pub fn build(config: &RuntimeConfig) -> Self {
        let system = config
            .system
            .clone()
            .or_else(|| Some(prompt::default_system(&config.cwd)));
        let system = if config.plan_mode {
            Some(match system {
                Some(text) if !text.is_empty() => format!("{text}\n\n{PLAN_PROMPT}"),
                _ => PLAN_PROMPT.to_string(),
            })
        } else {
            system
        };
        Self {
            prompt: PromptService {
                system,
                turn_context: config
                    .turn_context
                    .clone()
                    .or_else(|| Some(prompt::default_turn_context(&config.cwd))),
            },
        }
    }
}

impl Plugin for PromptPlugin {
    fn id(&self) -> &'static str {
        PROMPT_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(PROMPT_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[PROMPT_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.prompt.clone())?;
        Ok(())
    }
}

/// agent 插件：按运行时配置与已装配的服务构造 [AgentLoop] 并注册为服务。
///
/// 构造参数（模型、预算、计划模式、事件总线与调用方观察者）在工厂阶段从
/// [RuntimeConfig] 取好；provider、工具、审批/沙箱服务、提示词、遥测与 PTC 在
/// apply 阶段经 kernel 服务表注入，所以依赖顺序由 `requires` / `optional_requires`
/// 保证。
pub struct AgentPlugin {
    limits: BudgetLimits,
    plan_mode: bool,
    factory: Arc<dyn AgentFactory>,
    event_bus: Option<Arc<EventBus>>,
    observer: Option<Arc<dyn RunHooks>>,
    interceptors: Option<Arc<InterceptorRegistry>>,
}

impl AgentPlugin {
    /// 从运行时配置准备装配参数；真正的服务注入发生在 [Plugin::apply]。
    pub fn build(config: &RuntimeConfig) -> Self {
        Self {
            limits: config.limits,
            plan_mode: config.plan_mode,
            factory: config.agent_factory(),
            event_bus: config.event_bus.clone(),
            observer: config.observer.clone(),
            interceptors: config.interceptors.clone(),
        }
    }

    /// 用注入的服务构造循环；缺必需服务时返回 kernel 的 MissingService。
    fn assemble(&self, ctx: &Ctx) -> drust_kernel::Result<Arc<dyn Agent>> {
        let provider = ctx.require::<LlmService>()?.0.clone();
        let model_info = ctx.require::<ModelInfoService>()?;
        let tools = ctx.require::<ToolsService>()?.registry();
        let prompt = (*ctx.require::<PromptService>()?).clone();
        let approval = ctx.require::<ApprovalService>()?.policy.clone();
        let sandbox = ctx.require::<SandboxService>()?.sandbox.clone();
        let prune = ctx.require::<PruneService>()?.policy;
        // 下面三行是可缺省能力：行被删掉时按约定降级为关闭/无人可问，而不是报错。
        let asker = ctx
            .get::<AskerService>()
            .and_then(|service| service.asker.clone());
        let compaction = ctx
            .get::<CompactionService>()
            .and_then(|service| service.policy);
        let auto_title = ctx
            .get::<AutoTitleService>()
            .and_then(|service| service.policy);
        // 遥测行存在时由它统一 fan-out 内置遥测与调用方 observer；行被删掉时
        // 只剩 observer 本身，流式/嵌入观察者不能因此丢失。
        let hooks = ctx
            .get::<TelemetryService>()
            .map(|service| service.hooks())
            .or_else(|| self.observer.clone());
        // PTC 由 runtime-ptc 行装配：服务启用时模型只看到它提供的 run_code 工具表，
        // 执行器换成 PtcExecutor；行缺失或关闭时一律走普通工具执行。
        let (tools, executor) = match ctx.get::<PtcService>() {
            Some(service) if service.enabled() => {
                let executor = service
                    .executor
                    .clone()
                    .map(|executor| executor as Arc<dyn ToolExecutor>);
                (service.tools.clone(), executor)
            }
            _ => (tools, None),
        };
        let mut spec = AgentSpec::new(provider, model_info.model.clone(), tools);
        spec.system = prompt.system;
        spec.limits = self.limits;
        spec.turn_context = prompt.turn_context;
        spec.approval = Some(approval);
        spec.prune = Some(prune);
        spec.event_bus = self.event_bus.clone();
        spec.hooks = hooks;
        spec.plan_mode = self.plan_mode;
        spec.compaction = compaction;
        spec.auto_title = auto_title;
        spec.sandbox = sandbox;
        spec.question_asker = asker;
        spec.executor = executor;
        // 拦截链由 runtime-interceptors 行装配；行缺失时退回 RuntimeConfig 注入的注册表。
        spec.interceptors = ctx
            .get::<InterceptorService>()
            .map(|service| Arc::clone(service.registry()))
            .or_else(|| self.interceptors.clone());
        Ok(self.factory.build(spec))
    }
}

impl Plugin for AgentPlugin {
    fn id(&self) -> &'static str {
        AGENT_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(AGENT_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[AGENT_SERVICE]
    }

    fn requires(&self) -> &'static [ServiceKey] {
        &[
            LLM_SERVICE,
            MODEL_INFO_SERVICE,
            TOOLS_SERVICE,
            PROMPT_SERVICE,
            APPROVAL_SERVICE,
            SANDBOX_SERVICE,
            PRUNE_SERVICE,
        ]
    }

    fn optional_requires(&self) -> &'static [ServiceKey] {
        &[
            TELEMETRY_SERVICE,
            ASKER_SERVICE,
            COMPACTION_SERVICE,
            AUTO_TITLE_SERVICE,
            TEAM_SERVICE,
            PTC_SERVICE,
            MCP_SERVICE,
            INTERCEPTOR_SERVICE,
        ]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        let agent = self.assemble(ctx)?;
        ctx.provide(AgentService(agent))?;
        Ok(())
    }
}

/// 会话插件：拥有会话存储、打开会话并提供 writer 句柄。
pub struct SessionPlugin {
    config: RuntimeConfig,
    backend: SessionBackend,
}

impl SessionPlugin {
    /// 用运行时配置与默认存储后端创建会话插件；实际打开发生在 `apply`。
    pub fn new(config: &RuntimeConfig, backend: SessionBackend) -> Self {
        Self {
            config: config.clone(),
            backend,
        }
    }
}

impl Plugin for SessionPlugin {
    fn id(&self) -> &'static str {
        SESSION_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(SESSION_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[SESSION_SERVICE, SESSION_HANDLE_SERVICE]
    }

    fn requires(&self) -> &'static [ServiceKey] {
        &[MODEL_INFO_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        let model_info = ctx.require::<ModelInfoService>()?;
        let store: Arc<dyn SessionStore> = match self.config.session_store.clone() {
            Some(store) => store,
            None => match self.backend {
                SessionBackend::Fs => Arc::new(FsSessionStore::from_config(
                    &self.config,
                    &model_info.provider_label,
                    &model_info.model,
                )),
                SessionBackend::Memory => Arc::new(MemorySessionStore::from_config(
                    &self.config,
                    &model_info.provider_label,
                    &model_info.model,
                )),
            },
        };
        let service = SessionService::new(store);
        let writer = service
            .open(&self.config.data_dir, self.config.session_id.as_deref())
            .map_err(session_apply_error)?;
        ctx.provide(service)?;
        ctx.provide(SessionHandle::new(writer))?;
        Ok(())
    }
}

/// 会话打开失败通过 kernel 的 Apply 携带原始 RuntimeError；runtime 装配层会把它
/// 还原为原来的 RuntimeError（UnknownSession/InvalidSessionId/Session 等）。
fn session_apply_error(error: RuntimeError) -> drust_kernel::KernelError {
    drust_kernel::KernelError::Apply {
        id: SESSION_PLUGIN_ID.to_string(),
        source: Box::new(error),
    }
}

/// 遥测插件：把统一的 RunHooks 放进服务表。
pub struct TelemetryPlugin {
    config: RuntimeConfig,
    mode: crate::config::OutputMode,
}

impl TelemetryPlugin {
    /// 用运行时配置与生效输出模式创建遥测插件；hooks 在 `apply` 时按服务构造。
    pub fn build(config: &RuntimeConfig, mode: crate::config::OutputMode) -> Self {
        Self {
            config: config.clone(),
            mode,
        }
    }
}

impl Plugin for TelemetryPlugin {
    fn id(&self) -> &'static str {
        TELEMETRY_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(TELEMETRY_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[TELEMETRY_SERVICE, SUBAGENT_HOOKS_SERVICE]
    }

    fn requires(&self) -> &'static [ServiceKey] {
        &[MODEL_INFO_SERVICE, SESSION_HANDLE_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        let model_info = ctx.require::<ModelInfoService>()?;
        let session = ctx.require::<SessionHandle>()?;
        let service =
            telemetry::build_service(&self.config, self.mode, &model_info, session.session_id());
        let hooks = self.config.subagent_hooks.clone().unwrap_or_else(|| {
            telemetry::subagent_hooks(&self.config, &model_info, session.session_id())
        });
        ctx.provide(service)?;
        ctx.provide(SubagentHooksService::new(hooks))?;
        Ok(())
    }
}

/// 投影插件：把投影注册表放进服务表。
pub struct ProjectionPlugin {
    service: ProjectionService,
}

impl ProjectionPlugin {
    /// 用已构造好的投影服务创建插件。
    pub fn new(service: ProjectionService) -> Self {
        Self { service }
    }
}

impl Plugin for ProjectionPlugin {
    fn id(&self) -> &'static str {
        PROJECTION_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(PROJECTION_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[PROJECTION_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}

/// 调度插件：把 [`ScheduleService`] 放进服务表。
///
/// 服务只提供任务表、到期判定、触发编排与触发审计；它不启动 ticker、不自己跑
/// 会话（B15：定时只在桌面宿主存在，ticker 与窗口槽位归宿主适配）。行被删掉时
/// 没有 `ScheduleService`，`Runtime.schedule` 为 `None`；宿主据此降级为不提供调度
/// 能力，而不是拿到一个空实现。
pub struct SchedulePlugin {
    service: ScheduleService,
}

impl SchedulePlugin {
    /// 用已构造好的调度服务创建插件。
    pub fn new(service: ScheduleService) -> Self {
        Self { service }
    }
}

impl Plugin for SchedulePlugin {
    fn id(&self) -> &'static str {
        SCHEDULE_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        row_schema(SCHEDULE_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[SCHEDULE_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}

/// 按模式与后端构建沙箱；`DangerFullAccess` 返回 `None`。
///
/// `PathGuard` 只做路径判定并拒绝启动子进程；`Windows` 在非 Windows 平台明确报错。
/// 构造失败一律 fail-closed，绝不静默降级为无沙箱。
pub(crate) fn build_sandbox(
    mode: &SandboxMode,
    backend: SandboxBackend,
) -> Result<Option<Arc<dyn Sandbox>>, RuntimeError> {
    if matches!(mode, SandboxMode::DangerFullAccess) {
        return Ok(None);
    }
    match backend {
        SandboxBackend::PathGuard => Ok(Some(Arc::new(
            drust_sandbox::PathGuardSandbox::new(mode.clone())
                .map_err(|error| RuntimeError::Sandbox(error.to_string()))?,
        ))),
        SandboxBackend::Windows => build_windows_sandbox(mode),
        SandboxBackend::Auto => {
            #[cfg(windows)]
            {
                build_windows_sandbox(mode)
            }
            #[cfg(not(windows))]
            {
                Ok(Some(Arc::new(
                    drust_sandbox::PathGuardSandbox::new(mode.clone())
                        .map_err(|error| RuntimeError::Sandbox(error.to_string()))?,
                )))
            }
        }
    }
}

// 只有 Windows 平台有这个后端；其它平台返回明确错误而不是静默退回路径守卫。
#[cfg(windows)]
fn build_windows_sandbox(mode: &SandboxMode) -> Result<Option<Arc<dyn Sandbox>>, RuntimeError> {
    let sandbox: Arc<dyn Sandbox> = Arc::new(
        drust_sandbox_windows::WindowsSandbox::new(mode.clone())
            .map_err(|error| RuntimeError::Sandbox(error.to_string()))?,
    );
    Ok(Some(sandbox))
}

#[cfg(not(windows))]
fn build_windows_sandbox(_mode: &SandboxMode) -> Result<Option<Arc<dyn Sandbox>>, RuntimeError> {
    Err(RuntimeError::Sandbox(
        "the windows sandbox backend is not available on this platform".to_string(),
    ))
}
