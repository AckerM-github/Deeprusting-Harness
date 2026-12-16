//! 长期宿主服务（HostServices）与每轮上下文（TurnContext）。
//!
//! 组合仍然由插件行完成：`HostServices` 从一次已装配的 `Runtime` 服务表提取
//! 可跨轮复用的句柄（provider/模型元信息、会话 store、MCP 连接、调度、拦截器、
//! 提问通道、子会话 hooks），之后每轮通过 [`Host::turn`] 用这些注入缝构建新的
//! [Runtime]。每轮仍会重建工具表、agent、team、PTC、goal、workspace、遥测与
//! session writer 等轮级状态；不做运行中热替换或 per-agent 动态容器。

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use drust_agent::{InterceptorRegistry, SharedQuestionAsker};
use drust_llm::LlmProvider;
use drust_schedule::ScheduleService;

use crate::config::{RuntimeConfig, RuntimeError};
use crate::interceptor::InterceptorService;
use crate::mcp::McpService;
use crate::plugin::{AskerService, LlmService, ModelInfoService};
use crate::runtime::Runtime;
use crate::session::{SessionService, SessionStore};
use crate::telemetry::SubagentHooksService;

/// 可在多轮之间长期复用的宿主服务句柄。
///
/// 所有字段都是可选的能力句柄：行被删掉时对应字段为 `None`，下一轮照常按
/// 配置降级。`apply` 只填 [RuntimeConfig] 已有的注入缝，不绕过插件/内核。
#[derive(Clone, Default)]
pub struct HostServices {
    provider: Option<(Arc<dyn LlmProvider>, ModelInfoService)>,
    session_store: Option<Arc<dyn SessionStore>>,
    mcp_service: Option<McpService>,
    schedule_service: Option<ScheduleService>,
    interceptors: Option<Arc<InterceptorRegistry>>,
    asker: Option<SharedQuestionAsker>,
    subagent_hooks: Option<drust_team::HooksFactory>,
}

impl fmt::Debug for HostServices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostServices")
            .field(
                "provider",
                &self
                    .provider
                    .as_ref()
                    .map(|(provider, info)| (provider.name(), &info.provider_label, &info.model)),
            )
            .field("session_store", &self.session_store.is_some())
            .field("mcp_service", &self.mcp_service.is_some())
            .field("schedule_service", &self.schedule_service.is_some())
            .field("interceptors", &self.interceptors.is_some())
            .field("asker", &self.asker.is_some())
            .field("subagent_hooks", &self.subagent_hooks.is_some())
            .finish()
    }
}

impl HostServices {
    /// 从一次已装配的 `Runtime` 提取长期句柄；没有对应服务的字段保持 `None`。
    ///
    /// 这是"由插件构造、宿主持有"的交接点：首次 turn 仍由正常 `Runtime::build`
    /// 装配，之后宿主可以保留返回值并交给 [`Host`] 复用。
    pub fn from_runtime(runtime: &Runtime) -> Self {
        let provider = match (
            runtime.service::<LlmService>(),
            runtime.service::<ModelInfoService>(),
        ) {
            (Some(llm), Some(info)) => Some((llm.0.clone(), (*info).clone())),
            _ => None,
        };
        let session_store = runtime
            .service::<SessionService>()
            .map(|service| service.store());
        let mcp_service = runtime.mcp_host().filter(|mcp| mcp.0.server_count() > 0);
        let schedule_service = runtime
            .service::<ScheduleService>()
            .map(|service| (*service).clone());
        let interceptors = runtime
            .service::<InterceptorService>()
            .map(|service| service.registry().clone());
        let asker = runtime
            .service::<AskerService>()
            .and_then(|service| service.asker.clone());
        let subagent_hooks = runtime
            .service::<SubagentHooksService>()
            .map(|service| service.hooks());
        Self {
            provider,
            session_store,
            mcp_service,
            schedule_service,
            interceptors,
            asker,
            subagent_hooks,
        }
    }

    /// 把宿主句柄写进一轮的 [RuntimeConfig] 注入缝。
    ///
    /// 宿主值优先于该轮配置里的同名普通字段（例如 provider 实例、session_store、
    /// schedule_service、interceptors、asker、subagent_hooks、model_info）；
    /// 需要更换这些能力时应重建 Host，而不是在同一 Host 上逐轮改配置。
    pub fn apply(&self, config: &mut RuntimeConfig) {
        if let Some((provider, info)) = &self.provider {
            config.provider = Some(provider.clone());
            config.model_info = Some(info.clone());
            config.model = info.model.clone();
        }
        if let Some(store) = &self.session_store {
            config.session_store = Some(store.clone());
        }
        if let Some(mcp) = &self.mcp_service {
            config.mcp_service = Some(mcp.clone());
        }
        if let Some(schedule) = &self.schedule_service {
            config.schedule_service = Some(schedule.clone());
        }
        if let Some(registry) = &self.interceptors {
            config.interceptors = Some(registry.clone());
        }
        if let Some(asker) = &self.asker {
            config.asker = Some(asker.clone());
        }
        if let Some(hooks) = &self.subagent_hooks {
            config.subagent_hooks = Some(hooks.clone());
        }
    }
}

/// 长期宿主：持有一份 [HostServices]，按轮构建 [TurnContext]。
#[derive(Clone)]
pub struct Host {
    services: HostServices,
}

impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Host")
            .field("services", &self.services)
            .finish()
    }
}

impl Host {
    /// 用已提取的宿主服务创建 Host。
    pub fn from_services(services: HostServices) -> Self {
        Self { services }
    }

    /// 从一次已装配的 `Runtime` 提取宿主服务并创建 Host。
    pub fn from_runtime(runtime: &Runtime) -> Self {
        Self {
            services: HostServices::from_runtime(runtime),
        }
    }

    /// 构建首个 turn，并从它的服务表提取长期宿主服务。
    ///
    /// 返回的 Host 可继续用于后续 [`Host::turn`]；首个 TurnContext 已经打开会话，
    /// 由调用方正常取用 writer。
    pub async fn build(config: &RuntimeConfig) -> Result<(Self, TurnContext), RuntimeError> {
        let runtime = Runtime::build(config).await?;
        let host = Self::from_runtime(&runtime);
        Ok((host, TurnContext::new(runtime)))
    }

    /// 宿主服务集合（只读）。
    pub fn services(&self) -> &HostServices {
        &self.services
    }

    /// 用宿主服务构建下一轮运行时；轮级配置仍由调用方提供。
    pub async fn turn(&self, config: &RuntimeConfig) -> Result<TurnContext, RuntimeError> {
        let mut config = config.clone();
        self.services.apply(&mut config);
        Runtime::build(&config).await.map(TurnContext::new)
    }
}

/// 每轮/每 agent 的组装体：拥有本次 kernel 与会话 writer 的薄包装。
pub struct TurnContext {
    runtime: Runtime,
}

impl fmt::Debug for TurnContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnContext")
            .field("runtime", &self.runtime)
            .finish()
    }
}

impl TurnContext {
    /// 包装一次正常装配的 Runtime。
    pub fn new(runtime: Runtime) -> Self {
        Self { runtime }
    }

    /// 借用底层 Runtime（诊断、宿主导入）。
    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// 取出底层 Runtime（现有 headless 等仍按 Runtime 调用）。
    pub fn into_runtime(self) -> Runtime {
        self.runtime
    }
}

impl Deref for TurnContext {
    type Target = Runtime;

    fn deref(&self) -> &Self::Target {
        &self.runtime
    }
}

impl DerefMut for TurnContext {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.runtime
    }
}

impl Runtime {
    /// 从本次装配的服务表提取可跨轮复用的宿主持有句柄。
    pub fn host_services(&self) -> HostServices {
        HostServices::from_runtime(self)
    }
}
