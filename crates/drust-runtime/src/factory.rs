//! runtime 插件工厂：把 bundle 里的 runtime 行装配成 kernel 插件。
//!
//! kernel 自带的 assemble 是同步的，而 MCP 连接、子代理 host 等能力构建必须
//! 走 async。这里把「异步构建」与「同步挂载」拆开：先按行序调用工厂拿到插件，
//! 再一次性交给 kernel 做依赖排序与 apply。
//!
//! 工厂表按行里的 plugin 字段索引；行 id 与插件 id 必须一致，这样 bundle 的
//! 跨层 patch 语义在 runtime 行上也成立。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use drust_agent::InterceptorRegistry;
use drust_kernel::Plugin;
use drust_llm::{LlmProvider, ProviderRegistry, ProviderSpec};
use drust_schedule::ScheduleService;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

use crate::config::{ApprovalMode, RuntimeConfig, RuntimeError, SandboxBackend};
use crate::goal::{GoalPlugin, GoalRowConfig, GOAL_PLUGIN_ID};
use crate::interceptor::{InterceptorPlugin, InterceptorService, INTERCEPTOR_PLUGIN_ID};
use crate::mcp::McpPlugin;
use crate::plugin::ModelInfoService;
use crate::plugin::{
    AgentPlugin, ApprovalPlugin, ApprovalService, AskerPlugin, AskerService, AutoTitlePlugin,
    AutoTitleService, CompactionPlugin, CompactionService, PolicyPlugin, ProjectionPlugin,
    PromptPlugin, ProviderPlugin, PrunePlugin, PruneService, PtcPlugin, SandboxPlugin,
    SandboxService, SchedulePlugin, SessionPlugin, TeamPlugin, TelemetryPlugin, ToolsPlugin,
    WorkspacePlugin, AGENT_PLUGIN_ID, APPROVAL_PLUGIN_ID, ASKER_PLUGIN_ID, AUTO_TITLE_PLUGIN_ID,
    COMPACTION_PLUGIN_ID, MCP_PLUGIN_ID, POLICY_PLUGIN_ID, PROJECTION_PLUGIN_ID, PROMPT_PLUGIN_ID,
    PROVIDER_PLUGIN_ID, PRUNE_PLUGIN_ID, PTC_PLUGIN_ID, SANDBOX_PLUGIN_ID, SCHEDULE_PLUGIN_ID,
    SESSION_PLUGIN_ID, TEAM_PLUGIN_ID, TELEMETRY_PLUGIN_ID, TOOLS_PLUGIN_ID, WORKSPACE_PLUGIN_ID,
};
use crate::projection::ProjectionService;
use crate::session::SessionBackend;
use crate::telemetry;
use crate::workspace::WorkspaceService;

/// 构建一个 runtime 插件所需的输入。
///
/// 装配层只提供配置与 provider 候选表；provider 与 session 的构造、会话打开
/// 都在插件 `apply` 中完成（`runtime-provider` / `runtime-session`）。
pub struct BuildEnv {
    /// 运行时配置（原始配置，不预填会话 id 或解析后的模型）。
    pub config: RuntimeConfig,
    /// 可用的 provider 注册表。
    pub providers: ProviderRegistry,
}

impl fmt::Debug for BuildEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuildEnv")
            .field("config", &self.config)
            .field("providers", &self.providers.kinds())
            .finish()
    }
}

/// 一个 runtime 行的构建器。
#[async_trait]
pub trait RuntimeFactory: Send + Sync {
    /// 工厂名，与 bundle 行的 plugin 字段一致。
    fn id(&self) -> &'static str;

    /// 按行配置构建插件。
    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError>;
}

/// 工厂表：按工厂名索引。
#[derive(Default)]
pub struct FactoryRegistry {
    factories: BTreeMap<&'static str, Arc<dyn RuntimeFactory>>,
}

impl FactoryRegistry {
    /// 空表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册一个工厂；同名重复注册是编程错误。
    ///
    /// # Panics
    ///
    /// 当同一个工厂名被注册两次时 panic。
    pub fn register(&mut self, factory: impl RuntimeFactory + 'static) -> &mut Self {
        let id = factory.id();
        assert!(
            self.factories.insert(id, Arc::new(factory)).is_none(),
            "runtime factory {id} is registered twice"
        );
        self
    }

    /// 按工厂名取构建器。
    pub fn get(&self, id: &str) -> Option<Arc<dyn RuntimeFactory>> {
        self.factories.get(id).cloned()
    }

    /// 已注册的工厂名，升序。
    pub fn names(&self) -> Vec<&'static str> {
        self.factories.keys().copied().collect()
    }

    /// 内置工厂表：provider / tools / 团队 / 审批 / 沙箱 / 提问 / 压缩 / 剪枝 /
    /// 自动标题 / goal / prompt / session / workspace / telemetry / projection / mcp /
    /// ptc / schedule / interceptors / agent。
    pub fn default_registry() -> Self {
        let mut registry = Self::new();
        registry
            .register(ProviderFactory)
            .register(ToolsFactory)
            .register(TeamFactory)
            .register(GoalFactory)
            .register(ApprovalFactory)
            .register(SandboxFactory)
            .register(AskerFactory)
            .register(CompactionFactory)
            .register(PruneFactory)
            .register(AutoTitleFactory)
            .register(PolicyFactory)
            .register(PromptFactory)
            .register(SessionFactory)
            .register(WorkspaceFactory)
            .register(TelemetryFactory)
            .register(ProjectionFactory)
            .register(McpFactory)
            .register(PtcFactory)
            .register(ScheduleFactory)
            .register(InterceptorFactory)
            .register(AgentFactory);
        registry
    }
}

impl fmt::Debug for FactoryRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FactoryRegistry")
            .field("factories", &self.names())
            .finish()
    }
}

/// 解析一个 runtime 行的配置；空配置返回默认值。
///
/// 错误里只带行 id（即 factory id）：本层拿不到源文件，无法给出 TOML 行号。
/// 持有层路径的宿主（presets/runtime 装配层）可用
/// [drust_presets::locate_failure_in_layers] 把行 id 映射回文件与行号，
/// 而不要把整行 config 拼进错误——provider 行里可能含 api_key。
///
/// # Errors
///
/// 配置不是期望的 JSON 形状时返回 [RuntimeError::Config]。
pub(crate) fn row_config<T>(plugin: &str, config: &Value) -> Result<T, RuntimeError>
where
    T: DeserializeOwned + Default,
{
    if config.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(config.clone()).map_err(|error| RuntimeError::Config {
        plugin: plugin.to_string(),
        message: error.to_string(),
    })
}

/// tools 行目前没有行配置：MCP 的连接开关已随所有权移到 runtime-mcp 行。
/// 保留空结构体做 `deny_unknown_fields` 校验，旧配置里的 `mcp` 键会被明确拒绝，
/// 而不是悄悄失效。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ToolsRowConfig {}

/// MCP 行的可选配置：`mcp = false` 在本行覆盖 [RuntimeConfig::mcp]。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct McpRowConfig {
    mcp: Option<bool>,
}

/// team 行的可选配置：覆盖 RuntimeConfig 的委派开关。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TeamRowConfig {
    subagents: Option<bool>,
    async_agents: Option<bool>,
}

/// approval 行的可选配置。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ApprovalRowConfig {
    approval: Option<ApprovalMode>,
}

/// sandbox 行的可选配置：后端选择。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SandboxRowConfig {
    backend: Option<SandboxBackend>,
}

/// asker 行目前没有行配置。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AskerRowConfig {}

/// compaction 行目前没有行配置：压缩策略来自 [RuntimeConfig::compaction]。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CompactionRowConfig {}

/// prune 行目前没有行配置：剪枝策略来自 [RuntimeConfig::prune]。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PruneRowConfig {}

/// auto-title 行目前没有行配置：标题策略来自 [RuntimeConfig::auto_title]。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AutoTitleRowConfig {}

/// `runtime-policy` 行配置：四个布尔开关，缺省全部启用。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PolicyRowConfig {
    asker: Option<bool>,
    compaction: Option<bool>,
    prune: Option<bool>,
    auto_title: Option<bool>,
}

/// workspace 行的可选配置：覆盖 [RuntimeConfig::workspace_diff] 开关。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WorkspaceRowConfig {
    workspace_diff: Option<bool>,
}

/// prompt 行的可选配置。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PromptRowConfig {
    system: Option<String>,
    turn_context: Option<String>,
    plan_mode: Option<bool>,
}

/// agent 行目前没有行配置：循环参数（模型/预算/计划模式等）来自
/// [RuntimeConfig]，这里只做 `deny_unknown_fields` 校验，拼错的字段不会被忽略。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AgentRowConfig {}

/// schedule 行目前没有行配置：调度服务按数据目录持有任务表，这里只做
/// `deny_unknown_fields` 校验，拼错的字段不会被忽略。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ScheduleRowConfig {}

/// session 行的可选配置：默认存储后端；注入的 `RuntimeConfig.session_store` 优先。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SessionRowConfig {
    backend: Option<SessionBackend>,
}

/// projection 行目前没有行配置：投影注册表固定内置。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProjectionRowConfig {}

/// PTC 行的可选配置：是否启用与用哪个 CodeRunner 后端。
///
/// 字段全部可选；`enabled` 缺省按宿主开关 [RuntimeConfig::ptc] 判定，`backend`
/// 缺省回退到 [RuntimeConfig::ptc_backend]，再缺省为 `node`。未知字段被拒绝。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PtcRowConfig {
    /// 行级启用开关；`true` 时即使宿主没开 `--ptc` 也启用。
    enabled: Option<bool>,
    /// CodeRunner 后端名，例如 `node`。
    backend: Option<String>,
    /// 单段程序的时限（毫秒）；缺省 120 秒。
    timeout_ms: Option<u64>,
}

/// provider 行的可选配置：换供应商/模型只改这一行，不必重编译。
///
/// 字段全部可选，缺省时依次回退到 [RuntimeConfig::provider_spec] 与
/// [RuntimeConfig::model]；注入的 config.provider 优先，行配置不覆盖它。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderRowConfig {
    /// provider kind，例如 deepseek / openai / anthropic。
    pub kind: Option<String>,
    /// 模型名。
    pub model: Option<String>,
    /// API 端点；缺省用 adapter 的默认端点。
    pub base_url: Option<String>,
    /// API key；缺省时 adapter 还会回退到厂商环境变量。
    pub api_key: Option<String>,
}

impl ProviderRowConfig {
    /// 行里是否一个字段都没写。
    pub fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.model.is_none()
            && self.base_url.is_none()
            && self.api_key.is_none()
    }
}

/// 把 provider 行配置合并进运行时的 provider spec，得到实际要构建的供应商。
///
/// 优先级从高到低：provider 行字段 → [RuntimeConfig::provider_spec] →
/// [RuntimeConfig::model]（仅模型名）。返回 Ok(None) 表示沿用装配层已解析好的
/// provider：行里没有配置，或 config.provider 已被注入（桌面/测试注入优先）。
///
/// # Errors
///
/// 行配置给了 model/base_url 却没给 kind、且运行时也没有 provider_spec 时返回
/// [RuntimeError::Config]：此时无法凭空猜出要构建哪个供应商。
pub fn provider_row_spec(
    config: &RuntimeConfig,
    row: &ProviderRowConfig,
) -> Result<Option<ProviderSpec>, RuntimeError> {
    if row.is_empty() {
        return Ok(None);
    }
    if config.provider.is_some() {
        tracing::warn!(
            plugin = PROVIDER_PLUGIN_ID,
            "provider row config is ignored because a provider instance was injected"
        );
        return Ok(None);
    }

    let base = config.provider_spec.as_ref();
    let kind = trimmed(row.kind.as_deref())
        .or_else(|| trimmed(base.map(|spec| spec.kind.as_str())))
        .ok_or_else(|| RuntimeError::Config {
            plugin: PROVIDER_PLUGIN_ID.to_string(),
            message: "provider row config sets a provider but no kind; add kind to the row or set provider_spec".to_string(),
        })?;
    let model = trimmed(row.model.as_deref())
        .or_else(|| trimmed(base.map(|spec| spec.model.as_str())))
        .unwrap_or_else(|| config.model.clone());

    let mut spec = ProviderSpec::new(kind, model);
    if let Some(base_url) = trimmed(row.base_url.as_deref())
        .or_else(|| trimmed(base.and_then(|spec| spec.base_url.as_deref())))
    {
        spec = spec.with_base_url(base_url);
    }
    if let Some(api_key) = trimmed(row.api_key.as_deref())
        .or_else(|| trimmed(base.and_then(|spec| spec.api_key.as_deref())))
    {
        spec = spec.with_api_key(api_key);
    }
    // 自由格式 options 不属于行配置（deny_unknown_fields），只在 provider_spec 里保留。
    if let Some(base) = base {
        spec.options = base.options.clone();
    }
    Ok(Some(spec))
}

// 去掉首尾空白并把空串视为“未设置”。
fn trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// provider 行解析结果：生效的 spec 与已构建好的 provider 实例。
///
/// 单独起名是为了让工厂签名可读，也避免 clippy::type_complexity。
pub type RowProvider = (ProviderSpec, Arc<dyn LlmProvider>);

/// 按 provider 行的原始配置解析出实际要使用的 provider 实例。
///
/// 由 `ProviderFactory` 调用：`ProviderPlugin` 同时提供 `LlmService` 与
/// `ModelInfoService`，会话 header、`model.selected`、子代理与遥测都从
/// `ModelInfoService` 取生效的 provider 标签与模型名。
///
/// 返回 Ok(None) 表示行不存在/为空或注入实例优先；两种情况下调用方回退到
/// [RuntimeConfig::provider] / [RuntimeConfig::provider_spec]。
///
/// # Errors
///
/// 行配置结构非法时返回 [RuntimeError::Config]；需要构建 provider 但 kind 未知
/// 或凭据缺失时返回 [RuntimeError::Provider]。
pub fn provider_from_row(
    config: &RuntimeConfig,
    providers: &ProviderRegistry,
    config_value: &Value,
) -> Result<Option<RowProvider>, RuntimeError> {
    let row: ProviderRowConfig = row_config(PROVIDER_PLUGIN_ID, config_value)?;
    let Some(spec) = provider_row_spec(config, &row)? else {
        return Ok(None);
    };
    let provider = providers.build(&spec).map_err(RuntimeError::Provider)?;
    Ok(Some((spec, provider)))
}

struct ProviderFactory;

#[async_trait]
impl RuntimeFactory for ProviderFactory {
    fn id(&self) -> &'static str {
        PROVIDER_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        // provider 所有权在这里：优先级保持为注入实例 > 行配置 > provider_spec。
        // 注入实例存在时忽略行配置（provider_from_row 会 warn）。
        let (provider, model_info, schema) = if let Some((spec, provider)) =
            provider_from_row(&env.config, &env.providers, config)?
        {
            let schema = env
                .providers
                .describe(&spec.kind)
                .map(|metadata| metadata.config_schema);
            (
                provider,
                ModelInfoService::new(spec.kind.clone(), spec.model.clone()),
                schema,
            )
        } else if let Some(provider) = env.config.provider.clone() {
            let model_info = env.config.model_info.clone().unwrap_or_else(|| {
                ModelInfoService::new(provider.name().to_string(), env.config.model.clone())
            });
            (provider.clone(), model_info, None)
        } else {
            let spec = env
                .config
                .provider_spec
                .clone()
                .ok_or(RuntimeError::MissingProvider)?;
            let provider = env.providers.build(&spec).map_err(RuntimeError::Provider)?;
            let schema = env
                .providers
                .describe(&spec.kind)
                .map(|metadata| metadata.config_schema);
            (
                provider,
                ModelInfoService::new(spec.kind.clone(), spec.model.clone()),
                schema,
            )
        };
        Ok(Box::new(
            ProviderPlugin::new(provider, model_info).with_schema(schema),
        ))
    }
}

struct ToolsFactory;

#[async_trait]
impl RuntimeFactory for ToolsFactory {
    fn id(&self) -> &'static str {
        TOOLS_PLUGIN_ID
    }

    async fn build(
        &self,
        _env: &BuildEnv,
        config: &Value,
    ) -> Result<Box<dyn Plugin>, RuntimeError> {
        let _: ToolsRowConfig = row_config(TOOLS_PLUGIN_ID, config)?;
        Ok(Box::new(ToolsPlugin))
    }
}

struct TeamFactory;

#[async_trait]
impl RuntimeFactory for TeamFactory {
    fn id(&self) -> &'static str {
        TEAM_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let row: TeamRowConfig = row_config(TEAM_PLUGIN_ID, config)?;
        let mut config = env.config.clone();
        if let Some(subagents) = row.subagents {
            config.subagents = subagents;
        }
        if let Some(async_agents) = row.async_agents {
            config.async_agents = async_agents;
        }
        Ok(Box::new(TeamPlugin::build(
            &config,
            config.subagent_hooks.clone(),
        )))
    }
}

struct GoalFactory;

#[async_trait]
impl RuntimeFactory for GoalFactory {
    fn id(&self) -> &'static str {
        GOAL_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let _: GoalRowConfig = row_config(GOAL_PLUGIN_ID, config)?;
        Ok(Box::new(GoalPlugin::build(&env.config)))
    }
}

struct ApprovalFactory;

#[async_trait]
impl RuntimeFactory for ApprovalFactory {
    fn id(&self) -> &'static str {
        APPROVAL_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let row: ApprovalRowConfig = row_config(APPROVAL_PLUGIN_ID, config)?;
        let mut config = env.config.clone();
        if let Some(approval) = row.approval {
            config.approval = approval;
        }
        Ok(Box::new(ApprovalPlugin::new(ApprovalService {
            policy: config.approval_policy(),
        })))
    }
}

struct SandboxFactory;

#[async_trait]
impl RuntimeFactory for SandboxFactory {
    fn id(&self) -> &'static str {
        SANDBOX_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let row: SandboxRowConfig = row_config(SANDBOX_PLUGIN_ID, config)?;
        let sandbox = crate::plugin::build_sandbox(
            &env.config.sandbox,
            row.backend.unwrap_or(SandboxBackend::Auto),
        )?;
        Ok(Box::new(SandboxPlugin::new(SandboxService { sandbox })))
    }
}

struct AskerFactory;

#[async_trait]
impl RuntimeFactory for AskerFactory {
    fn id(&self) -> &'static str {
        ASKER_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let _: AskerRowConfig = row_config(ASKER_PLUGIN_ID, config)?;
        Ok(Box::new(AskerPlugin::new(AskerService {
            asker: env.config.asker.clone(),
        })))
    }
}

struct CompactionFactory;

#[async_trait]
impl RuntimeFactory for CompactionFactory {
    fn id(&self) -> &'static str {
        COMPACTION_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let _: CompactionRowConfig = row_config(COMPACTION_PLUGIN_ID, config)?;
        Ok(Box::new(CompactionPlugin::new(CompactionService {
            policy: env.config.compaction,
        })))
    }
}

struct PruneFactory;

#[async_trait]
impl RuntimeFactory for PruneFactory {
    fn id(&self) -> &'static str {
        PRUNE_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let _: PruneRowConfig = row_config(PRUNE_PLUGIN_ID, config)?;
        Ok(Box::new(PrunePlugin::new(PruneService {
            policy: env.config.prune,
        })))
    }
}

struct AutoTitleFactory;

#[async_trait]
impl RuntimeFactory for AutoTitleFactory {
    fn id(&self) -> &'static str {
        AUTO_TITLE_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let _: AutoTitleRowConfig = row_config(AUTO_TITLE_PLUGIN_ID, config)?;
        Ok(Box::new(AutoTitlePlugin::new(AutoTitleService {
            policy: env.config.auto_title,
        })))
    }
}

struct PolicyFactory;

#[async_trait]
impl RuntimeFactory for PolicyFactory {
    fn id(&self) -> &'static str {
        POLICY_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let row: PolicyRowConfig = row_config(POLICY_PLUGIN_ID, config)?;
        let asker = row.asker.unwrap_or(true).then(|| AskerService {
            asker: env.config.asker.clone(),
        });
        let compaction = row.compaction.unwrap_or(true).then_some(CompactionService {
            policy: env.config.compaction,
        });
        let prune = row.prune.unwrap_or(true).then_some(PruneService {
            policy: env.config.prune,
        });
        let auto_title = row.auto_title.unwrap_or(true).then_some(AutoTitleService {
            policy: env.config.auto_title,
        });
        Ok(Box::new(PolicyPlugin::new(
            asker, compaction, prune, auto_title,
        )))
    }
}

struct PromptFactory;

#[async_trait]
impl RuntimeFactory for PromptFactory {
    fn id(&self) -> &'static str {
        PROMPT_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let row: PromptRowConfig = row_config(PROMPT_PLUGIN_ID, config)?;
        let mut config = env.config.clone();
        if let Some(system) = row.system {
            config.system = Some(system);
        }
        if let Some(turn_context) = row.turn_context {
            config.turn_context = Some(turn_context);
        }
        if let Some(plan_mode) = row.plan_mode {
            config.plan_mode = plan_mode;
        }
        Ok(Box::new(PromptPlugin::build(&config)))
    }
}

struct SessionFactory;

#[async_trait]
impl RuntimeFactory for SessionFactory {
    fn id(&self) -> &'static str {
        SESSION_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let row: SessionRowConfig = row_config(SESSION_PLUGIN_ID, config)?;
        Ok(Box::new(SessionPlugin::new(
            &env.config,
            row.backend.unwrap_or_default(),
        )))
    }
}

struct TelemetryFactory;

struct WorkspaceFactory;

#[async_trait]
impl RuntimeFactory for WorkspaceFactory {
    fn id(&self) -> &'static str {
        WORKSPACE_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let row: WorkspaceRowConfig = row_config(WORKSPACE_PLUGIN_ID, config)?;
        let enabled = row.workspace_diff.unwrap_or(env.config.workspace_diff);
        Ok(Box::new(WorkspacePlugin::new(WorkspaceService::new(
            enabled,
        ))))
    }
}

#[async_trait]
impl RuntimeFactory for TelemetryFactory {
    fn id(&self) -> &'static str {
        TELEMETRY_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let row: telemetry::TelemetryRowConfig = row_config(TELEMETRY_PLUGIN_ID, config)?;
        Ok(Box::new(TelemetryPlugin::build(
            &env.config,
            row.output.unwrap_or(env.config.output),
        )))
    }
}

struct ProjectionFactory;

#[async_trait]
impl RuntimeFactory for ProjectionFactory {
    fn id(&self) -> &'static str {
        PROJECTION_PLUGIN_ID
    }

    async fn build(
        &self,
        _env: &BuildEnv,
        config: &Value,
    ) -> Result<Box<dyn Plugin>, RuntimeError> {
        let _: ProjectionRowConfig = row_config(PROJECTION_PLUGIN_ID, config)?;
        Ok(Box::new(ProjectionPlugin::new(ProjectionService::new())))
    }
}

struct McpFactory;

#[async_trait]
impl RuntimeFactory for McpFactory {
    fn id(&self) -> &'static str {
        MCP_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        // MCP 的连接、工具收集、工具注册与服务提供都归本行：不再有“tools 行
        // 连好、mcp 行只挂空服务兜底”的第二条路径。
        let row: McpRowConfig = row_config(MCP_PLUGIN_ID, config)?;
        let mut config = env.config.clone();
        if let Some(mcp) = row.mcp {
            config.mcp = mcp;
        }
        if config.mcp {
            if let Some(service) = env.config.mcp_service.clone() {
                return Ok(Box::new(McpPlugin::from_service(service).await?));
            }
        }
        Ok(Box::new(McpPlugin::build(&config).await?))
    }
}

/// `runtime-ptc` 行未写 `timeout_ms` 时的单段程序时限。
const DEFAULT_PTC_TIMEOUT: Duration = Duration::from_secs(120);

struct PtcFactory;

#[async_trait]
impl RuntimeFactory for PtcFactory {
    fn id(&self) -> &'static str {
        PTC_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let row: PtcRowConfig = row_config(PTC_PLUGIN_ID, config)?;
        // 宿主开关（--ptc / RuntimeConfig.ptc）与行级开关任一为真即启用；默认两者皆关。
        let enabled = env.config.ptc || row.enabled.unwrap_or(false);
        let backend = trimmed(row.backend.as_deref())
            .or_else(|| trimmed(env.config.ptc_backend.as_deref()))
            .unwrap_or_else(|| "node".to_string());
        let timeout = match row.timeout_ms {
            Some(0) => {
                return Err(RuntimeError::Config {
                    plugin: PTC_PLUGIN_ID.to_string(),
                    message: "timeout_ms must be greater than 0".to_string(),
                })
            }
            Some(ms) => Duration::from_millis(ms),
            None => DEFAULT_PTC_TIMEOUT,
        };
        // 关闭时连后端注册表都不构造：不探测 node、不调用任何 runner 工厂。
        let runner = if enabled {
            let registry = env.config.ptc_runners.clone().unwrap_or_default();
            let runner = registry
                .build(&backend)
                .ok_or_else(|| RuntimeError::Config {
                    plugin: PTC_PLUGIN_ID.to_string(),
                    message: format!(
                        "unknown code runner backend {backend:?}; known backends: {}",
                        registry.kinds().join(", ")
                    ),
                })?;
            Some(runner)
        } else {
            None
        };
        Ok(Box::new(PtcPlugin::new(runner, timeout)))
    }
}

struct ScheduleFactory;

#[async_trait]
impl RuntimeFactory for ScheduleFactory {
    fn id(&self) -> &'static str {
        SCHEDULE_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let _: ScheduleRowConfig = row_config(SCHEDULE_PLUGIN_ID, config)?;
        // 宿主注入优先（固定时钟或进程级共享引擎）；否则按数据目录新建一份。
        let service = env
            .config
            .schedule_service
            .clone()
            .unwrap_or_else(|| ScheduleService::new(&env.config.data_dir));
        Ok(Box::new(SchedulePlugin::new(service)))
    }
}

/// interceptors 行目前没有行配置：注册表可由 RuntimeConfig 注入，缺省为空表。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct InterceptorRowConfig {}

struct InterceptorFactory;

#[async_trait]
impl RuntimeFactory for InterceptorFactory {
    fn id(&self) -> &'static str {
        INTERCEPTOR_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let _: InterceptorRowConfig = row_config(INTERCEPTOR_PLUGIN_ID, config)?;
        let registry = env
            .config
            .interceptors
            .clone()
            .unwrap_or_else(|| Arc::new(InterceptorRegistry::new()));
        Ok(Box::new(InterceptorPlugin::new(InterceptorService::new(
            registry,
        ))))
    }
}

struct AgentFactory;

#[async_trait]
impl RuntimeFactory for AgentFactory {
    fn id(&self) -> &'static str {
        AGENT_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let _: AgentRowConfig = row_config(AGENT_PLUGIN_ID, config)?;
        Ok(Box::new(AgentPlugin::build(&env.config)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use drust_llm::{LlmError, LlmEvent, ModelReply, ModelRequest};

    /// 不需要网络的假 provider，只用于“注入优先”的测试。
    struct FakeProvider;

    #[async_trait]
    impl LlmProvider for FakeProvider {
        fn name(&self) -> &str {
            "fake"
        }

        async fn stream(
            &self,
            _request: ModelRequest,
            _tx: tokio::sync::mpsc::Sender<LlmEvent>,
        ) -> Result<ModelReply, LlmError> {
            Err(LlmError::Protocol("fake provider".to_string()))
        }
    }

    fn runtime_config() -> RuntimeConfig {
        // 这里只用到路径键，不会真的读写文件，因此临时目录可以立即丢弃。
        RuntimeConfig::new(std::env::temp_dir())
    }

    fn row(kind: Option<&str>, model: Option<&str>) -> ProviderRowConfig {
        ProviderRowConfig {
            kind: kind.map(str::to_owned),
            model: model.map(str::to_owned),
            base_url: None,
            api_key: None,
        }
    }

    #[test]
    // 行里没写配置：沿用装配层解析好的 provider，不重造。
    fn an_empty_provider_row_keeps_the_assembled_provider() {
        let config =
            runtime_config().with_provider_spec(ProviderSpec::new("deepseek", "deepseek-chat"));
        assert!(provider_row_spec(&config, &ProviderRowConfig::default())
            .expect("empty row is not an error")
            .is_none());
    }

    #[test]
    // 只改模型：kind 与 base_url/api_key 从 provider_spec 回退。
    fn a_row_model_overrides_only_the_model() {
        let config = runtime_config().with_provider_spec(
            ProviderSpec::new("deepseek", "deepseek-chat")
                .with_base_url("https://api.deepseek.com/v1")
                .with_api_key("spec-key"),
        );
        let spec = provider_row_spec(&config, &row(None, Some("deepseek-reasoner")))
            .expect("row merges into the provider spec")
            .expect("a configured row yields a spec");
        assert_eq!(spec.kind, "deepseek");
        assert_eq!(spec.model, "deepseek-reasoner");
        assert_eq!(
            spec.base_url.as_deref(),
            Some("https://api.deepseek.com/v1")
        );
        assert_eq!(spec.api_key.as_deref(), Some("spec-key"));
    }

    #[test]
    // 换供应商：行字段全部覆盖，不需要重编译。
    fn a_row_can_switch_the_whole_provider() {
        let config =
            runtime_config().with_provider_spec(ProviderSpec::new("deepseek", "deepseek-chat"));
        let row = ProviderRowConfig {
            kind: Some("openai".to_string()),
            model: Some("gpt-4o-mini".to_string()),
            base_url: Some("https://proxy.example/v1".to_string()),
            api_key: Some("row-key".to_string()),
        };
        let spec = provider_row_spec(&config, &row)
            .expect("row merges")
            .expect("a configured row yields a spec");
        assert_eq!(spec.kind, "openai");
        assert_eq!(spec.model, "gpt-4o-mini");
        assert_eq!(spec.base_url.as_deref(), Some("https://proxy.example/v1"));
        assert_eq!(spec.api_key.as_deref(), Some("row-key"));
    }

    #[test]
    // 没有 provider_spec 时，模型名回退到 RuntimeConfig.model。
    fn a_row_without_a_spec_falls_back_to_the_runtime_model() {
        let mut config = runtime_config();
        config.model = "fallback-model".to_string();
        let spec = provider_row_spec(&config, &row(Some("anthropic"), None))
            .expect("kind is enough to build a provider")
            .expect("a configured row yields a spec");
        assert_eq!(spec.kind, "anthropic");
        assert_eq!(spec.model, "fallback-model");
    }

    #[test]
    // 只有 model/base_url 而无法确定 kind 时，报带行 id 的配置错误而不是 panic。
    fn a_row_that_cannot_pick_a_provider_kind_is_a_config_error() {
        let error = provider_row_spec(&runtime_config(), &row(None, Some("gpt-4o-mini")))
            .expect_err("without kind or provider_spec the provider is undecidable");
        match error {
            RuntimeError::Config { plugin, message } => {
                assert_eq!(plugin, PROVIDER_PLUGIN_ID);
                assert!(message.contains("kind"), "message lacks kind: {message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    // 注入的 provider 优先：桌面/测试传入的实例不会被行配置替换。
    fn an_injected_provider_wins_over_the_row_config() {
        let config = runtime_config().with_provider(Arc::new(FakeProvider));
        assert!(
            provider_row_spec(&config, &row(Some("openai"), Some("gpt-4o-mini")))
                .expect("an injected provider is not an error")
                .is_none()
        );
    }

    #[test]
    // 行配置里的未知字段必须被拒绝，避免拼写错误静默失效。
    fn unknown_provider_row_fields_are_rejected() {
        let error = row_config::<ProviderRowConfig>(
            PROVIDER_PLUGIN_ID,
            &serde_json::json!({ "modle": "gpt-4o-mini" }),
        )
        .expect_err("typos must not be silently ignored");
        match error {
            RuntimeError::Config { plugin, message } => {
                assert_eq!(plugin, PROVIDER_PLUGIN_ID);
                assert!(
                    message.contains("modle"),
                    "message lacks the field: {message}"
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    fn providers_with_deepseek() -> ProviderRegistry {
        let mut registry = ProviderRegistry::new();
        if let Some(factory) = drust_llm_catalog::default_provider_registry().get("deepseek") {
            registry.register(factory);
        }
        registry
    }

    #[test]
    // 装配层用行配置解析出的 spec 必须和 LlmService 实际拿到的 provider 一致。
    fn provider_from_row_builds_the_provider_the_row_asks_for() {
        let config = runtime_config();
        let value = serde_json::json!({
            "kind": "deepseek",
            "model": "deepseek-reasoner",
            "base_url": "https://api.deepseek.com/v1",
            "api_key": "row-key"
        });
        let (spec, provider) = provider_from_row(&config, &providers_with_deepseek(), &value)
            .expect("a well formed row builds a provider")
            .expect("a configured row is not None");
        assert_eq!(spec.kind, "deepseek");
        assert_eq!(spec.model, "deepseek-reasoner");
        assert_eq!(provider.name(), "deepseek");
    }

    #[test]
    // 没有行配置时装配层自己解析，helper 不越权构造 provider。
    fn provider_from_row_returns_none_for_an_empty_row() {
        assert!(provider_from_row(
            &runtime_config(),
            &providers_with_deepseek(),
            &serde_json::json!({})
        )
        .expect("an empty row is not an error")
        .is_none());
    }

    #[test]
    // 注入实例优先：即使行里写了完整配置也不构建新 provider。
    fn provider_from_row_returns_none_when_a_provider_is_injected() {
        let config = runtime_config().with_provider(Arc::new(FakeProvider));
        // 空注册表即可：一旦尝试构建就会因 UnknownProvider 失败。
        assert!(provider_from_row(
            &config,
            &ProviderRegistry::new(),
            &serde_json::json!({ "kind": "openai", "model": "gpt-4o-mini" })
        )
        .expect("an injected provider is not an error")
        .is_none());
    }

    #[test]
    // 行里写了未注册的 kind：错误带已知 kind 列表，装配层可原样报给用户。
    fn provider_from_row_reports_unknown_kinds() {
        let result = provider_from_row(
            &runtime_config(),
            &providers_with_deepseek(),
            &serde_json::json!({ "kind": "nope", "model": "x", "api_key": "k" }),
        );
        // Ok 分支持有 Arc<dyn LlmProvider>（不实现 Debug），不能直接用 expect_err。
        let error = match result {
            Ok(_) => panic!("unknown kinds must fail"),
            Err(error) => error,
        };
        match error {
            RuntimeError::Provider(LlmError::UnknownProvider { kind, known }) => {
                assert_eq!(kind, "nope");
                assert_eq!(known, vec!["deepseek".to_string()]);
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    // 从 schema 的 properties 生成一份全部字段都出现的样例配置。
    fn schema_sample(schema: &serde_json::Value) -> serde_json::Value {
        let properties = schema["properties"]
            .as_object()
            .expect("schema has a properties object");
        let mut sample = serde_json::Map::new();
        for (name, spec) in properties {
            sample.insert(name.clone(), schema_sample_value(spec));
        }
        serde_json::Value::Object(sample)
    }

    // 为单个 schema 字段挑一个合法值：枚举取第一个；其余按 type 给最小样例。
    fn schema_sample_value(spec: &serde_json::Value) -> serde_json::Value {
        if let Some(values) = spec.get("enum").and_then(serde_json::Value::as_array) {
            return values
                .first()
                .cloned()
                .expect("an enum schema lists at least one value");
        }
        match spec.get("type").and_then(serde_json::Value::as_str) {
            Some("boolean") => serde_json::json!(true),
            Some("string") => serde_json::json!("sample"),
            Some("integer") => {
                serde_json::json!(spec
                    .get("minimum")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(1))
            }
            Some("number") => {
                serde_json::json!(spec
                    .get("minimum")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(1.0))
            }
            Some("array") => serde_json::json!([]),
            Some("object") => serde_json::json!({}),
            other => panic!("schema field has an unsupported type {other:?}"),
        }
    }

    // schema 与行配置结构体必须同源：字段集合一致、schema 样例能被结构体反序列化、
    // 未知字段被结构体与 additionalProperties=false 同时拒绝。
    fn assert_row_schema_matches<T>(plugin: &str, probe: serde_json::Value)
    where
        T: serde::de::DeserializeOwned,
    {
        let schema = drust_plugin_schema::runtime_row_schema(plugin)
            .unwrap_or_else(|| panic!("{plugin} has no registered schema"));
        assert_eq!(schema["type"], "object", "{plugin}");
        assert_eq!(schema["additionalProperties"], false, "{plugin}");
        let properties = schema["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{plugin} schema lacks properties"));
        let schema_keys: std::collections::BTreeSet<&str> =
            properties.keys().map(String::as_str).collect();
        let probe_keys: std::collections::BTreeSet<&str> = probe
            .as_object()
            .unwrap_or_else(|| panic!("{plugin} probe must be an object"))
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            schema_keys, probe_keys,
            "{plugin}: schema fields drifted from the row config"
        );

        // schema 能描述的字段都必须被结构体接受（schema ⊆ struct）。
        let sample = schema_sample(&schema);
        let _: T = serde_json::from_value(sample.clone()).unwrap_or_else(|error| {
            panic!("{plugin}: schema sample {sample} rejected by row config: {error}")
        });
        // probe 列出结构体的全部字段，用来反向检查结构体字段没有漏进 schema。
        let _: T = serde_json::from_value(probe.clone()).unwrap_or_else(|error| {
            panic!("{plugin}: probe {probe} rejected by row config: {error}")
        });
        // 未知字段必须被 deny_unknown_fields 拒绝。
        let mut unknown = sample;
        unknown["__unknown_field__"] = serde_json::json!(true);
        assert!(
            serde_json::from_value::<T>(unknown).is_err(),
            "{plugin}: unknown field must be rejected by the row config"
        );
    }

    #[test]
    // 每个 runtime 行配置结构体与共享 schema 目录逐字段一致（含空配置行）。
    fn row_config_structs_match_their_schemas() {
        assert_row_schema_matches::<ProviderRowConfig>(
            PROVIDER_PLUGIN_ID,
            serde_json::json!({
                "kind": "deepseek",
                "model": "deepseek-chat",
                "base_url": "http://localhost/v1",
                "api_key": "key"
            }),
        );
        assert_row_schema_matches::<ToolsRowConfig>(TOOLS_PLUGIN_ID, serde_json::json!({}));
        assert_row_schema_matches::<McpRowConfig>(
            MCP_PLUGIN_ID,
            serde_json::json!({ "mcp": true }),
        );
        assert_row_schema_matches::<TeamRowConfig>(
            TEAM_PLUGIN_ID,
            serde_json::json!({ "subagents": true, "async_agents": false }),
        );
        assert_row_schema_matches::<GoalRowConfig>(GOAL_PLUGIN_ID, serde_json::json!({}));
        assert_row_schema_matches::<ApprovalRowConfig>(
            APPROVAL_PLUGIN_ID,
            serde_json::json!({ "approval": "deny" }),
        );
        assert_row_schema_matches::<SandboxRowConfig>(
            SANDBOX_PLUGIN_ID,
            serde_json::json!({ "backend": "path-guard" }),
        );
        assert_row_schema_matches::<WorkspaceRowConfig>(
            WORKSPACE_PLUGIN_ID,
            serde_json::json!({ "workspace_diff": false }),
        );
        assert_row_schema_matches::<PromptRowConfig>(
            PROMPT_PLUGIN_ID,
            serde_json::json!({
                "system": "be brief",
                "turn_context": "ctx",
                "plan_mode": true
            }),
        );
        assert_row_schema_matches::<PtcRowConfig>(
            PTC_PLUGIN_ID,
            serde_json::json!({ "enabled": true, "backend": "node", "timeout_ms": 1000 }),
        );
        assert_row_schema_matches::<ScheduleRowConfig>(SCHEDULE_PLUGIN_ID, serde_json::json!({}));
        assert_row_schema_matches::<crate::telemetry::TelemetryRowConfig>(
            TELEMETRY_PLUGIN_ID,
            serde_json::json!({ "output": "quiet" }),
        );
        assert_row_schema_matches::<AgentRowConfig>(AGENT_PLUGIN_ID, serde_json::json!({}));
        assert_row_schema_matches::<InterceptorRowConfig>(
            INTERCEPTOR_PLUGIN_ID,
            serde_json::json!({}),
        );
        assert_row_schema_matches::<AskerRowConfig>(ASKER_PLUGIN_ID, serde_json::json!({}));
        assert_row_schema_matches::<CompactionRowConfig>(
            COMPACTION_PLUGIN_ID,
            serde_json::json!({}),
        );
        assert_row_schema_matches::<PruneRowConfig>(PRUNE_PLUGIN_ID, serde_json::json!({}));
        assert_row_schema_matches::<AutoTitleRowConfig>(
            AUTO_TITLE_PLUGIN_ID,
            serde_json::json!({}),
        );
        assert_row_schema_matches::<PolicyRowConfig>(
            POLICY_PLUGIN_ID,
            serde_json::json!({
                "asker": true,
                "compaction": false,
                "prune": true,
                "auto_title": false
            }),
        );
        assert_row_schema_matches::<SessionRowConfig>(
            SESSION_PLUGIN_ID,
            serde_json::json!({ "backend": "memory" }),
        );
        assert_row_schema_matches::<ProjectionRowConfig>(
            PROJECTION_PLUGIN_ID,
            serde_json::json!({}),
        );
    }
}
