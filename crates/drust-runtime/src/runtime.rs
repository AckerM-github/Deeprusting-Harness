//! 运行时本体：从 kernel 的服务表读出装配结果。

use std::fmt;
use std::sync::Arc;

use drust_agent::{
    ApprovalPolicy, CompactionPolicy, PrunePolicy, SharedQuestionAsker, TitlePolicy,
};
use drust_kernel::{Kernel, Mounted};
use drust_llm::LlmProvider;
use drust_sandbox::Sandbox;
use drust_tools::Registry;

use crate::config::{RuntimeConfig, RuntimeError};
use crate::plugin::{
    default_provider_registry, LlmService, PolicyPlugin, PolicyService, PromptPlugin,
    PromptService, ProviderPlugin, ToolsPlugin, ToolsService,
};

/// 装配好的运行时：headless 直接把它铺到 [`drust_agent::AgentLoop`] 上。
pub struct Runtime {
    /// 当前 provider。
    pub provider: Arc<dyn LlmProvider>,
    /// 最终工具表。
    pub tools: Registry,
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
    /// 系统提示。
    pub system: Option<String>,
    /// 每轮附加上下文。
    pub turn_context: Option<String>,
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let approval = match &self.approval {
            ApprovalPolicy::Allow => "allow",
            ApprovalPolicy::Deny => "deny",
            ApprovalPolicy::Ask { .. } => "ask",
        };
        f.debug_struct("Runtime")
            .field("provider", &self.provider.name())
            .field("tools", &self.tools.names())
            .field("approval", &approval)
            .field(
                "sandbox",
                &self.sandbox.as_ref().map(|sandbox| sandbox.name()),
            )
            .field("asker", &self.asker.is_some())
            .field("compaction", &self.compaction)
            .field("prune", &self.prune)
            .field("auto_title", &self.auto_title)
            .field("system", &self.system.is_some())
            .field("turn_context", &self.turn_context.is_some())
            .finish()
    }
}

impl Runtime {
    /// 从 kernel 的服务表构造运行时。
    ///
    /// 这里用 [`Kernel::get`] 而不是 `ctx.require`：装配结束时内核就该完整，
    /// 缺服务只可能是插件实现错误，所以按 `MissingService` 报错。
    fn from_kernel(kernel: &Kernel) -> Result<Self, RuntimeError> {
        let llm = kernel
            .get::<LlmService>()
            .ok_or(RuntimeError::MissingService {
                service: "LlmService",
            })?;
        let tools = kernel
            .get::<ToolsService>()
            .ok_or(RuntimeError::MissingService {
                service: "ToolsService",
            })?;
        let policy = kernel
            .get::<PolicyService>()
            .ok_or(RuntimeError::MissingService {
                service: "PolicyService",
            })?;
        let prompt = kernel
            .get::<PromptService>()
            .ok_or(RuntimeError::MissingService {
                service: "PromptService",
            })?;
        Ok(Self {
            provider: llm.0.clone(),
            tools: tools.0.clone(),
            approval: policy.approval.clone(),
            sandbox: policy.sandbox.clone(),
            asker: policy.asker.clone(),
            compaction: policy.compaction,
            prune: policy.prune,
            auto_title: policy.auto_title,
            system: prompt.system.clone(),
            turn_context: prompt.turn_context.clone(),
        })
    }
}

/// 装配运行时：挂载四个插件，再由 kernel 按依赖顺序应用它们。
///
/// 能力准备（preset、MCP、subagent、沙箱、提示词）都在插件工厂里完成，这里
/// 只有「挂载」与「读服务」两步，没有任何手写分支。
pub async fn assemble(config: &RuntimeConfig) -> Result<Runtime, RuntimeError> {
    let provider = resolve_provider(config)?;
    let tools = ToolsPlugin::build(config, &provider).await?;
    let policy = PolicyPlugin::build(config)?;
    let prompt = PromptPlugin::build(config);
    let kernel = Kernel::builder()
        .mount(Mounted::bare(ProviderPlugin::new(provider)))
        .mount(Mounted::bare(tools))
        .mount(Mounted::bare(policy))
        .mount(Mounted::bare(prompt))
        .build()?;
    Runtime::from_kernel(&kernel)
}

/// 取 provider：已构造好的实例优先，否则按 spec 用内置注册表构造。
///
/// 两条路径都没有时报 [RuntimeError::MissingProvider]；未知 kind 会以
/// [RuntimeError::Provider] 透出注册表的已知列表，调用方不需要自己维护。
fn resolve_provider(config: &RuntimeConfig) -> Result<Arc<dyn LlmProvider>, RuntimeError> {
    if let Some(provider) = config.provider.clone() {
        return Ok(provider);
    }
    let spec = config
        .provider_spec
        .as_ref()
        .ok_or(RuntimeError::MissingProvider)?;
    default_provider_registry()
        .build(spec)
        .map_err(RuntimeError::Provider)
}
