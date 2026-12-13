//! 能力插件：provider / tools / policy / prompt / session / telemetry / projection。
//!
//! 每个插件在构造时完成自己的准备工作（可能失败），在 `Plugin::apply` 里只
//! 做一件事：把准备好的结果放进 kernel 服务表。这样 `apply` 永远不会失败，
//! 错误都带着上下文在装配阶段返回。

use std::sync::Arc;

use drust_agent::{
    ApprovalPolicy, CompactionPolicy, PrunePolicy, SharedQuestionAsker, TitlePolicy,
};
use drust_core::SessionId;
use drust_kernel::{Ctx, Plugin};
use drust_llm::{LlmProvider, ProviderRegistry, ProviderSpec};
use drust_llm_anthropic::AnthropicFactory;
use drust_llm_deepseek::DeepSeekFactory;
use drust_sandbox::{Sandbox, SandboxMode};
use drust_team::{ParentInfo, ProgressTx, SubagentHost, TeamRuntime};
use drust_tools::Registry;
use serde_json::Value;

use crate::config::{RuntimeConfig, RuntimeError};
use crate::mcp::{McpRuntime, McpService};
use crate::projection::ProjectionService;
use crate::prompt;
use crate::session::SessionService;
use crate::telemetry::TelemetryService;

/// provider 插件的 id。
pub const PROVIDER_PLUGIN_ID: &str = "runtime-provider";
/// 工具插件的 id。
pub const TOOLS_PLUGIN_ID: &str = "runtime-tools";
/// 策略插件的 id。
pub const POLICY_PLUGIN_ID: &str = "runtime-policy";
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

/// 类型化服务：已注册好的工具表。
#[derive(Clone, Debug)]
pub struct ToolsService(
    /// 最终工具注册表。
    pub Registry,
);

/// 类型化服务：运行策略。
#[derive(Clone)]
pub struct PolicyService {
    /// 审批策略。
    pub approval: ApprovalPolicy,
    /// 沙箱；`None` 表示完全放行。
    pub sandbox: Option<Arc<dyn Sandbox>>,
    /// 提问通道。
    pub asker: Option<SharedQuestionAsker>,
    /// 压缩策略。
    pub compaction: Option<CompactionPolicy>,
    /// 工具结果裁剪策略。
    pub prune: PrunePolicy,
    /// 自动标题策略。
    pub auto_title: Option<TitlePolicy>,
}

/// 类型化服务：提示词。
#[derive(Clone, Debug)]
pub struct PromptService {
    /// 系统提示；`None` 表示不带系统提示。
    pub system: Option<String>,
    /// 每轮附加上下文。
    pub turn_context: Option<String>,
}

/// provider 插件：provider 由调用方构造好，这里只负责放进服务表。
pub struct ProviderPlugin {
    provider: Arc<dyn LlmProvider>,
}

impl ProviderPlugin {
    /// 用已构造好的 provider 创建插件。
    pub fn new(provider: Arc<dyn LlmProvider>) -> Self {
        Self { provider }
    }

    /// 从声明式 spec 构造：选哪种 wire 由注册表决定，插件本身只持有结果。
    pub fn from_spec(
        spec: &ProviderSpec,
        registry: &ProviderRegistry,
    ) -> Result<Self, RuntimeError> {
        let provider = registry.build(spec).map_err(RuntimeError::Provider)?;
        Ok(Self::new(provider))
    }
}

/// 内置 provider 注册表：deepseek、anthropic 与 openai。
///
/// headless、cli 与 desktop 共用这张表，所以切换 provider 只改配置；新增一种
/// provider 也只需要在这里注册，未知 kind 的报错会自动带上完整的已知列表。
pub fn default_provider_registry() -> ProviderRegistry {
    ProviderRegistry::new()
        .with(Arc::new(AnthropicFactory::new()))
        .with(Arc::new(DeepSeekFactory::new()))
        .with(Arc::new(drust_llm_openai::OpenAiFactory::new()))
}

impl Plugin for ProviderPlugin {
    fn id(&self) -> &'static str {
        PROVIDER_PLUGIN_ID
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(LlmService(self.provider.clone()));
        Ok(())
    }
}

/// 工具插件：把 base registry、MCP 工具、subagent 工具合成一张最终表。
pub struct ToolsPlugin {
    tools: Registry,
    /// MCP 宿主；ToolsPlugin 是真正连接 MCP 的地方，所以也由它提供
    /// McpService，runtime-mcp 行只做兜底。
    mcp: McpService,
}

impl ToolsPlugin {
    /// 按配置构建最终工具表。
    ///
    /// 顺序与历史行为一致：preset/内置 → MCP → subagent；subagent host 收到的
    /// 是注册之前的工具快照，所以子 agent 永远不能再派生子 agent。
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
        let mut tools = base_tools(config)?;
        // 先连 MCP 再注册：连接失败要么按 startup 策略失败，要么进 status。
        let mcp = McpService(Arc::new(McpRuntime::start(config).await?));
        mcp.0.register_tools(&mut tools).await?;
        if config.subagents {
            let session_id = config
                .session_id
                .as_deref()
                .ok_or(RuntimeError::MissingSessionId)?;
            let parent = SessionId::parse(session_id)
                .map_err(|error| RuntimeError::InvalidSessionId(error.to_string()))?;
            let mut host = SubagentHost::new(
                provider.clone(),
                config.model.clone(),
                tools.clone(),
                config.sessions_dir(),
            )
            .with_max_depth(2)
            // 子 agent 必须和父 agent 一样受沙箱与审批约束，否则可以用委派绕过。
            .with_approval(config.approval_policy());
            if let Some(sandbox) = build_sandbox(&config.sandbox)? {
                host = host.with_sandbox(sandbox);
            }
            if let Some(factory) = hooks {
                // 每个子会话单独建 hooks：它自带 session_id 与单轮状态，不能共用。
                host = host.with_hooks_factory(factory);
            }
            if let Some(bus) = config.event_bus.clone() {
                // 子 agent 默认继承父总线：策略 hook 不该靠委派绕过。
                host = host.with_event_bus(bus);
            }
            let host = Arc::new(host);
            let info = ParentInfo {
                session_id: parent,
                depth: 0,
                cwd: config.cwd.clone(),
            };
            if config.async_agents {
                // 异步委派：每一轮装配都要共享同一个运行时，否则上一轮 spawn 的
                // 子代理在下一轮的 list/wait 里就消失了。
                let runtime = team_runtime(
                    session_id,
                    Arc::clone(&host),
                    info.clone(),
                    config.subagent_progress.clone(),
                )?;
                for tool in runtime.tools() {
                    tools.register(tool)?;
                }
            } else {
                tools.register(host.tool(info.clone()))?;
            }
            tools.register(host.team_tool(info))?;
        }
        Ok(Self { tools, mcp })
    }
}

impl Plugin for ToolsPlugin {
    fn id(&self) -> &'static str {
        TOOLS_PLUGIN_ID
    }

    fn requires(&self) -> &'static [&'static str] {
        &[PROVIDER_PLUGIN_ID]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(ToolsService(self.tools.clone()));
        ctx.provide(self.mcp.clone());
        Ok(())
    }
}

/// 策略插件：审批、沙箱、提问、压缩、裁剪、自动标题。
pub struct PolicyPlugin {
    policy: PolicyService,
}

impl PolicyPlugin {
    /// 按配置构建策略；沙箱创建失败会在这里报错。
    pub fn build(config: &RuntimeConfig) -> Result<Self, RuntimeError> {
        Ok(Self {
            policy: PolicyService {
                approval: config.approval_policy(),
                sandbox: build_sandbox(&config.sandbox)?,
                asker: config.asker.clone(),
                compaction: config.compaction,
                prune: config.prune,
                auto_title: config.auto_title,
            },
        })
    }
}

impl Plugin for PolicyPlugin {
    fn id(&self) -> &'static str {
        POLICY_PLUGIN_ID
    }

    fn requires(&self) -> &'static [&'static str] {
        &[TOOLS_PLUGIN_ID]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.policy.clone());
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

/// 构建沙箱，除非模式是完全放行。
///
/// `DangerFullAccess` 保持不受限的启动路径，默认行为与没有沙箱时完全一致；
/// Windows 用受限 token + Job Object；其它平台退回路径级后备（读写按工作区
/// 判定，子进程一律拒绝），宁可失败也不静默放行。
pub(crate) fn build_sandbox(mode: &SandboxMode) -> Result<Option<Arc<dyn Sandbox>>, RuntimeError> {
    if matches!(mode, SandboxMode::DangerFullAccess) {
        return Ok(None);
    }
    #[cfg(windows)]
    let sandbox: Arc<dyn Sandbox> = Arc::new(
        drust_sandbox_windows::WindowsSandbox::new(mode.clone())
            .map_err(|error| RuntimeError::Sandbox(error.to_string()))?,
    );
    #[cfg(not(windows))]
    let sandbox: Arc<dyn Sandbox> = Arc::new(
        drust_sandbox::PathGuardSandbox::new(mode.clone())
            .map_err(|error| RuntimeError::Sandbox(error.to_string()))?,
    );
    Ok(Some(sandbox))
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

/// 基础工具表：preset 的工具，或内置四组。
fn base_tools(config: &RuntimeConfig) -> Result<Registry, RuntimeError> {
    match &config.preset {
        Some(name) => Ok(drust_presets::load(Some(&config.data_dir), name)
            .map_err(|error| RuntimeError::Preset(error.to_string()))?
            .tools()),
        None => Ok(drust_tools_builtin::builtin_registry()?),
    }
}
