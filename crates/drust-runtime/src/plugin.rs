//! 能力插件：provider / tools / 审批 / 沙箱 / 提问 / 压缩 / 剪枝 / 自动标题 /
//! prompt / session / telemetry / projection / agent。
//!
//! 每个插件在构造时完成自己的准备工作（可能失败），在 `Plugin::apply` 里只
//! 做一件事：把准备好的结果放进 kernel 服务表。这样 `apply` 永远不会失败，
//! 错误都带着上下文在装配阶段返回。

use std::sync::Arc;

use drust_agent::{
    Agent, AgentFactory, AgentSpec, ApprovalPolicy, BudgetLimits, CompactionPolicy, EventBus,
    PrunePolicy, RunHooks, SharedQuestionAsker, TitlePolicy, ToolExecutor,
};
use drust_core::SessionId;
use drust_kernel::{Ctx, Plugin};
use drust_llm::{LlmProvider, ProviderRegistry, ProviderSpec};
use drust_presets::{ToolHost, HOST_PLUGIN_ID};
use drust_sandbox::{Sandbox, SandboxMode};
use drust_team::{ParentInfo, ProgressTx, SubagentHost, TeamRuntime};
use drust_tools::Registry;
use serde_json::Value;

use crate::config::SandboxBackend;
use crate::config::{RuntimeConfig, RuntimeError};
use crate::mcp::{McpRuntime, McpService};
use crate::projection::ProjectionService;
use crate::prompt;
use crate::session::SessionService;
use crate::telemetry::TelemetryService;

/// provider 插件的 id。
pub const PROVIDER_PLUGIN_ID: &str = "runtime-provider";
/// agent 插件的 id。
pub const AGENT_PLUGIN_ID: &str = "runtime-agent";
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
/// 提示词插件的 id。
pub const PROMPT_PLUGIN_ID: &str = "runtime-prompt";
/// 会话插件的 id。
pub const SESSION_PLUGIN_ID: &str = "runtime-session";
/// 遥测插件的 id。
pub const TELEMETRY_PLUGIN_ID: &str = "runtime-telemetry";
/// 投影插件的 id。
pub const PROJECTION_PLUGIN_ID: &str = "runtime-projection";
/// MCP host 插件的 id。
pub const MCP_PLUGIN_ID: &str = "runtime-mcp";

/// 类型化服务：当前 provider。
#[derive(Clone)]
pub struct LlmService(
    /// 已构造好的 provider。
    pub Arc<dyn LlmProvider>,
);

/// 类型化服务：装配好的 agent 循环。
///
/// 循环本身由 runtime-agent 行提供；headless 等宿主只拿到它并调用 run/resume，
/// 不再自己构造循环或拼接能力参数。
#[derive(Clone)]
pub struct AgentService(
    /// 循环本体；一次装配只有一个，可被多次 run/resume 调用。
    pub Arc<dyn Agent>,
);

/// 类型化服务：已注册好的工具表。
#[derive(Clone, Debug)]
pub struct ToolsService(
    /// 最终工具注册表。
    pub Registry,
);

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
    /// 选中 provider 的 runtime-provider 行配置 schema；未从候选工厂构建时为 None。
    schema: Option<Value>,
}

impl ProviderPlugin {
    /// 用已构造好的 provider 创建插件。
    pub fn new(provider: Arc<dyn LlmProvider>) -> Self {
        Self {
            provider,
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
        Ok(Self::new(provider).with_schema(schema))
    }
}

impl Plugin for ProviderPlugin {
    fn id(&self) -> &'static str {
        PROVIDER_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        self.schema.clone()
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(LlmService(self.provider.clone()));
        Ok(())
    }
}

/// 工具插件：在工具行之后收口共享工具表，并合入 MCP / subagent 工具。
///
/// 基础工具由主 kernel 上的工具行先注册进 [ToolHost]；本插件在 apply 阶段
/// （工具行已全部应用）把 MCP 与 subagent 工具补进同一张表，再把最终快照作为
/// [ToolsService] 交给后续插件（如 runtime-agent）。
pub struct ToolsPlugin {
    config: RuntimeConfig,
    provider: Arc<dyn LlmProvider>,
    hooks: Option<drust_team::HooksFactory>,
    /// 子代理工具的父会话 id；`subagents = false` 时为 `None`。
    parent: Option<SessionId>,
    /// 构造期算好的审批策略，供子代理宿主继承。
    approval: ApprovalPolicy,
    /// 构造期按配置建好的沙箱，供子代理宿主继承。
    sandbox: Option<Arc<dyn Sandbox>>,
    /// MCP 宿主；ToolsPlugin 是真正连接 MCP 的地方，所以也由它提供
    /// McpService，runtime-mcp 行只做兜底。
    mcp: McpService,
    /// 构造期连接 MCP 时拿到的工具；apply 时再合入共享工具表。
    mcp_tools: Registry,
}

impl ToolsPlugin {
    /// 按配置准备工具收口参数并连接 MCP。
    ///
    /// 基础工具不再在这里构造：它们由主 kernel 上的工具行注册。真正合表发生在
    /// [Plugin::apply]，那时工具行已全部应用。
    pub async fn build(
        config: &RuntimeConfig,
        provider: &Arc<dyn LlmProvider>,
    ) -> Result<Self, RuntimeError> {
        Self::build_with(config, provider, config.subagent_hooks.clone()).await
    }

    /// 与 [ToolsPlugin::build] 相同，但子代理 hooks 工厂由装配层显式传入。
    ///
    /// runtime 装配阶段可能改用遥测插件行统一构造的 hooks，所以这里不再直接
    /// 读 config.subagent_hooks；None 表示子会话不带遥测。
    pub async fn build_with(
        config: &RuntimeConfig,
        provider: &Arc<dyn LlmProvider>,
        hooks: Option<drust_team::HooksFactory>,
    ) -> Result<Self, RuntimeError> {
        // 先连 MCP：连接失败要么按 startup 策略失败，要么进 status。
        let mcp = McpService(Arc::new(McpRuntime::start(config).await?));
        let mut mcp_tools = Registry::new();
        mcp.0.register_tools(&mut mcp_tools).await?;
        let parent = if config.subagents {
            let session_id = config
                .session_id
                .as_deref()
                .ok_or(RuntimeError::MissingSessionId)?;
            Some(
                SessionId::parse(session_id)
                    .map_err(|error| RuntimeError::InvalidSessionId(error.to_string()))?,
            )
        } else {
            None
        };
        let approval = config.approval_policy();
        let sandbox = build_sandbox(&config.sandbox, SandboxBackend::Auto)?;
        Ok(Self {
            config: config.clone(),
            provider: provider.clone(),
            hooks,
            parent,
            approval,
            sandbox,
            mcp,
            mcp_tools,
        })
    }
}

impl Plugin for ToolsPlugin {
    fn id(&self) -> &'static str {
        TOOLS_PLUGIN_ID
    }

    fn requires(&self) -> &'static [&'static str] {
        &[PROVIDER_PLUGIN_ID, HOST_PLUGIN_ID]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        let host = ctx.require::<ToolHost>()?;
        let mut tools = host.registry();
        // MCP 工具先于 subagent 工具进入表里（与历史顺序一致）。
        for name in self.mcp_tools.names() {
            if let Some(tool) = self.mcp_tools.get(name) {
                tools
                    .register(tool)
                    .map_err(|source| self.apply_error(source))?;
            }
        }
        if let Some(parent) = &self.parent {
            // subagent host 收到注册子代理工具之前的快照，所以子 agent 不能再派生子代理。
            let child_tools = tools.clone();
            let mut host = SubagentHost::new(
                self.provider.clone(),
                self.config.model.clone(),
                child_tools,
                self.config.sessions_dir(),
            )
            // 子代理与主循环共用同一个实现工厂：替换循环是编译期选项，不能只换一半。
            .with_agent_factory(self.config.agent_factory())
            .with_max_depth(2)
            // 子 agent 必须和父 agent 一样受沙箱与审批约束，否则可以用委派绕过。
            .with_approval(self.approval.clone());
            if let Some(sandbox) = &self.sandbox {
                host = host.with_sandbox(Arc::clone(sandbox));
            }
            if let Some(factory) = &self.hooks {
                // 每个子会话单独建 hooks：它自带 session_id 与单轮状态，不能共用。
                host = host.with_hooks_factory(factory.clone());
            }
            if let Some(bus) = self.config.event_bus.clone() {
                // 子 agent 默认继承父总线：策略 hook 不该靠委派绕过。
                host = host.with_event_bus(bus);
            }
            let subagent_host = Arc::new(host);
            let info = ParentInfo {
                session_id: parent.clone(),
                depth: 0,
                cwd: self.config.cwd.clone(),
            };
            if self.config.async_agents {
                // 异步委派：每一轮装配都要共享同一个运行时，否则上一轮 spawn 的
                // 子代理在下一轮的 list/wait 里就消失了。
                let session_id = self.config.session_id.as_deref().unwrap_or_default();
                let runtime = team_runtime(
                    session_id,
                    Arc::clone(&subagent_host),
                    info.clone(),
                    self.config.subagent_progress.clone(),
                )
                .map_err(|error| self.apply_error(error))?;
                for tool in runtime.tools() {
                    tools
                        .register(tool)
                        .map_err(|source| self.apply_error(source))?;
                }
            } else {
                tools
                    .register(subagent_host.tool(info.clone()))
                    .map_err(|source| self.apply_error(source))?;
            }
            tools
                .register(subagent_host.team_tool(info))
                .map_err(|source| self.apply_error(source))?;
        }
        let final_tools = tools.clone();
        drop(tools);
        ctx.provide(ToolsService(final_tools));
        ctx.provide(self.mcp.clone());
        Ok(())
    }
}

impl ToolsPlugin {
    // 把收口阶段的工具/子代理装配错误统一包成带插件 id 的 Apply 失败。
    fn apply_error(&self, error: impl std::fmt::Display + 'static) -> drust_kernel::KernelError {
        drust_kernel::KernelError::Apply {
            id: TOOLS_PLUGIN_ID.to_string(),
            source: Box::new(ApplySource(error.to_string())),
        }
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

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone());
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

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone());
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

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone());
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

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone());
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

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone());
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

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone());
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

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.prompt.clone());
        Ok(())
    }
}

/// agent 插件：按运行时配置与已装配的服务构造 [AgentLoop] 并注册为服务。
///
/// 构造参数（模型、预算、计划模式、PTC、事件总线与调用方观察者）在工厂阶段
/// 从 [RuntimeConfig] 取好；provider、工具、策略、提示词与遥测在 apply 阶段经
/// kernel 服务表注入，所以依赖顺序由 `requires` / `optional_requires` 保证。
pub struct AgentPlugin {
    model: String,
    limits: BudgetLimits,
    plan_mode: bool,
    ptc: bool,
    factory: Arc<dyn AgentFactory>,
    event_bus: Option<Arc<EventBus>>,
    observer: Option<Arc<dyn RunHooks>>,
}

impl AgentPlugin {
    /// 从运行时配置准备装配参数；真正的服务注入发生在 [Plugin::apply]。
    pub fn build(config: &RuntimeConfig) -> Self {
        Self {
            model: config.model.clone(),
            limits: config.limits,
            plan_mode: config.plan_mode,
            ptc: config.ptc,
            factory: config.agent_factory(),
            event_bus: config.event_bus.clone(),
            observer: config.observer.clone(),
        }
    }

    /// 用注入的服务构造循环；缺必需服务时返回 kernel 的 MissingService。
    fn assemble(&self, ctx: &Ctx) -> drust_kernel::Result<Arc<dyn Agent>> {
        let provider = ctx.require::<LlmService>()?.0.clone();
        let tools = ctx.require::<ToolsService>()?.0.clone();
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
        // PTC 模式下模型只看到 run_code：工具表换成只含它的注册表，执行器换成
        // PTC，程序里的每次工具调用再由宿主按原注册表执行（仍受审批与沙箱约束）。
        let (tools, executor) = if self.ptc {
            let executor = Arc::new(
                drust_ptc::PtcExecutor::new(
                    Arc::new(drust_ptc::NodeRunner::new()),
                    tools,
                    std::time::Duration::from_secs(120),
                )
                .allow_all_registered(),
            );
            let registry = executor.registry();
            (registry, Some(executor as Arc<dyn ToolExecutor>))
        } else {
            (tools, None)
        };
        let mut spec = AgentSpec::new(provider, self.model.clone(), tools);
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
        Ok(self.factory.build(spec))
    }
}

impl Plugin for AgentPlugin {
    fn id(&self) -> &'static str {
        AGENT_PLUGIN_ID
    }

    fn requires(&self) -> &'static [&'static str] {
        &[
            PROVIDER_PLUGIN_ID,
            TOOLS_PLUGIN_ID,
            PROMPT_PLUGIN_ID,
            APPROVAL_PLUGIN_ID,
            SANDBOX_PLUGIN_ID,
            PRUNE_PLUGIN_ID,
        ]
    }

    fn optional_requires(&self) -> &'static [&'static str] {
        &[
            TELEMETRY_PLUGIN_ID,
            ASKER_PLUGIN_ID,
            COMPACTION_PLUGIN_ID,
            AUTO_TITLE_PLUGIN_ID,
        ]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        let agent = self.assemble(ctx)?;
        ctx.provide(AgentService(agent));
        Ok(())
    }
}

/// 会话插件：把会话存储放进服务表。
pub struct SessionPlugin {
    service: SessionService,
}

impl SessionPlugin {
    /// 用已构造好的会话服务创建插件。
    pub fn new(service: SessionService) -> Self {
        Self { service }
    }
}

impl Plugin for SessionPlugin {
    fn id(&self) -> &'static str {
        SESSION_PLUGIN_ID
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone());
        Ok(())
    }
}

/// 遥测插件：把统一的 RunHooks 放进服务表。
pub struct TelemetryPlugin {
    service: TelemetryService,
}

impl TelemetryPlugin {
    /// 用已构造好的遥测服务创建插件。
    pub fn new(service: TelemetryService) -> Self {
        Self { service }
    }
}

impl Plugin for TelemetryPlugin {
    fn id(&self) -> &'static str {
        TELEMETRY_PLUGIN_ID
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone());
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

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone());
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

/// 进程级的异步委派运行时表，按父会话 id 复用。
///
/// 装配是每轮重来的，而 `spawn_agent` 派出去的子代理活过多轮；如果把运行时
/// 挂在一次装配上，第二次装配就会看到一个空表。所以这里按会话缓存，第一次
/// 装配时创建的 host（provider / 模型 / 工具快照）就是该会话的团队宿主。
fn team_runtime(
    session_id: &str,
    host: Arc<SubagentHost>,
    info: ParentInfo,
    bus: Option<ProgressTx>,
) -> Result<Arc<TeamRuntime>, RuntimeError> {
    static RUNTIMES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Arc<TeamRuntime>>>,
    > = std::sync::OnceLock::new();
    let table = RUNTIMES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut table = table
        .lock()
        .map_err(|_| RuntimeError::Sandbox("the team runtime table is poisoned".to_string()))?;
    if let Some(runtime) = table.get(session_id) {
        // 进程级缓存：运行时按父会话复用，但总线每轮都要换：本轮没人观察就
        // 关掉旧转发，有人观察就把旧转发指向新总线（运行中的子代理也重起转发）。
        let runtime = Arc::clone(runtime);
        runtime.set_progress_bus(bus);
        return Ok(runtime);
    }
    let runtime = match bus {
        Some(bus) => TeamRuntime::with_progress_bus(host, info, bus),
        None => TeamRuntime::new(host, info),
    };
    table.insert(session_id.to_string(), Arc::clone(&runtime));
    Ok(runtime)
}
