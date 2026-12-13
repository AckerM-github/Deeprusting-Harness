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

use async_trait::async_trait;
use drust_kernel::Plugin;
use drust_llm::{LlmProvider, ProviderRegistry};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

use crate::config::{ApprovalMode, RuntimeConfig, RuntimeError};
use crate::mcp::{McpPlugin, McpRuntime, McpService};
use crate::plugin::{
    PolicyPlugin, ProjectionPlugin, PromptPlugin, ProviderPlugin, SessionPlugin, TelemetryPlugin,
    ToolsPlugin, MCP_PLUGIN_ID, POLICY_PLUGIN_ID, PROJECTION_PLUGIN_ID, PROMPT_PLUGIN_ID,
    PROVIDER_PLUGIN_ID, SESSION_PLUGIN_ID, TELEMETRY_PLUGIN_ID, TOOLS_PLUGIN_ID,
};
use crate::projection::ProjectionService;
use crate::session::SessionService;
use crate::telemetry;

/// 构建一个 runtime 插件所需的输入。
///
/// 装配层先把 provider 与 session 准备好，再按行序构建插件，所以所有工厂看到
/// 的是同一份已确定 session_id 的配置。
pub struct BuildEnv {
    /// 生效中的运行时配置；session_id 已填入本次会话。
    pub config: RuntimeConfig,
    /// 可用的 provider 注册表。
    pub providers: ProviderRegistry,
    /// 已构造好的当前 provider。
    pub provider: Arc<dyn LlmProvider>,
    /// 会话服务：新建或打开会话的唯一通道。
    pub session: SessionService,
    /// 当前会话 id。
    pub session_id: String,
    /// 子代理 hooks 工厂；装配层已决定是否启用遥测。
    pub subagent_hooks: Option<drust_team::HooksFactory>,
}

impl fmt::Debug for BuildEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuildEnv")
            .field("config", &self.config)
            .field("provider", &self.provider.name())
            .field("session", &self.session)
            .field("session_id", &self.session_id)
            .field("subagent_hooks", &self.subagent_hooks.is_some())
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

    /// 内置工厂表：provider / tools / policy / prompt / session / telemetry /
    /// projection / mcp。
    pub fn default_registry() -> Self {
        let mut registry = Self::new();
        registry
            .register(ProviderFactory)
            .register(ToolsFactory)
            .register(PolicyFactory)
            .register(PromptFactory)
            .register(SessionFactory)
            .register(TelemetryFactory)
            .register(ProjectionFactory)
            .register(McpFactory);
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
/// # Errors
///
/// 配置不是期望的 JSON 形状时返回 [RuntimeError::Config]，错误里带行 id。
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

/// tools 行的可选配置。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ToolsRowConfig {
    preset: Option<String>,
    subagents: Option<bool>,
    async_agents: Option<bool>,
    mcp: Option<bool>,
}

/// policy 行的可选配置。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PolicyRowConfig {
    approval: Option<ApprovalMode>,
}

/// prompt 行的可选配置。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PromptRowConfig {
    system: Option<String>,
    turn_context: Option<String>,
    plan_mode: Option<bool>,
}

struct ProviderFactory;

#[async_trait]
impl RuntimeFactory for ProviderFactory {
    fn id(&self) -> &'static str {
        PROVIDER_PLUGIN_ID
    }

    async fn build(
        &self,
        env: &BuildEnv,
        _config: &Value,
    ) -> Result<Box<dyn Plugin>, RuntimeError> {
        Ok(Box::new(ProviderPlugin::new(env.provider.clone())))
    }
}

struct ToolsFactory;

#[async_trait]
impl RuntimeFactory for ToolsFactory {
    fn id(&self) -> &'static str {
        TOOLS_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        let row: ToolsRowConfig = row_config(TOOLS_PLUGIN_ID, config)?;
        let mut config = env.config.clone();
        if let Some(preset) = row.preset {
            config.preset = Some(preset);
        }
        if let Some(subagents) = row.subagents {
            config.subagents = subagents;
        }
        if let Some(async_agents) = row.async_agents {
            config.async_agents = async_agents;
        }
        if let Some(mcp) = row.mcp {
            config.mcp = mcp;
        }
        let tools =
            ToolsPlugin::build_with(&config, &env.provider, env.subagent_hooks.clone()).await?;
        Ok(Box::new(tools))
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
        let mut config = env.config.clone();
        if let Some(approval) = row.approval {
            config.approval = approval;
        }
        Ok(Box::new(PolicyPlugin::build(&config)?))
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

    async fn build(
        &self,
        env: &BuildEnv,
        _config: &Value,
    ) -> Result<Box<dyn Plugin>, RuntimeError> {
        Ok(Box::new(SessionPlugin::new(env.session.clone())))
    }
}

struct TelemetryFactory;

#[async_trait]
impl RuntimeFactory for TelemetryFactory {
    fn id(&self) -> &'static str {
        TELEMETRY_PLUGIN_ID
    }

    async fn build(&self, env: &BuildEnv, config: &Value) -> Result<Box<dyn Plugin>, RuntimeError> {
        Ok(Box::new(TelemetryPlugin::new(telemetry::build_service(
            env, config,
        )?)))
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
        _config: &Value,
    ) -> Result<Box<dyn Plugin>, RuntimeError> {
        Ok(Box::new(ProjectionPlugin::new(ProjectionService::new())))
    }
}

struct McpFactory;

#[async_trait]
impl RuntimeFactory for McpFactory {
    fn id(&self) -> &'static str {
        MCP_PLUGIN_ID
    }

    async fn build(
        &self,
        _env: &BuildEnv,
        _config: &Value,
    ) -> Result<Box<dyn Plugin>, RuntimeError> {
        // 真正的 host 由 runtime-tools 行连接并 provide；本行只是兜底：
        // 单独挂 runtime-mcp 时也能拿到一个 server_count=0 的空服务，
        // 而 apply 不会覆盖已有的 McpService。
        let empty = McpService(Arc::new(McpRuntime::empty()));
        Ok(Box::new(McpPlugin::build(empty)))
    }
}
