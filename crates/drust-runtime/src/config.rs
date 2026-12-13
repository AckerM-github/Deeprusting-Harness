//! 运行时配置与错误类型。
//!
//! 这是 headless 与 runtime 之间唯一的配置边界：headless 依赖 runtime，方向
//! 不能反，所以这里不引用 `HeadlessConfig`，而是自己定义一份等价的声明。

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use drust_agent::{
    ApprovalPolicy, Approver, CompactionPolicy, DenyAll, PrunePolicy, SharedQuestionAsker,
    TitlePolicy,
};
use drust_kernel::KernelError;
use drust_llm::{LlmError, LlmProvider, ProviderSpec};
use drust_sandbox::SandboxMode;
use drust_tools::ToolError;

/// 审批询问的默认超时，与 headless 的 `APPROVAL_TIMEOUT` 一致。
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);

/// 审批策略的声明式来源。
///
/// 真正可执行的是 [`drust_agent::ApprovalPolicy`]；这里只表达「用哪一档」，
/// 因为 approver 的构造（可能是 CLI 的交互式实现）不属于 runtime 的职责。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalMode {
    /// 不询问，直接放行。
    #[default]
    Allow,
    /// 不询问，直接拒绝。
    Deny,
    /// 询问 approver；没有 approver 时按拒绝处理。
    Ask,
}

/// 装配一个 [`crate::Runtime`] 所需的全部输入。
///
/// 所有字段都是声明；真正创建沙箱、注册工具、连接 MCP 的动作发生在
/// [`crate::assemble`] 里，由对应插件完成。
#[derive(Clone)]
pub struct RuntimeConfig {
    /// 数据目录；`mcp.toml` 与默认 sessions 目录都在它下面。
    pub data_dir: PathBuf,
    /// 会话目录；`None` 表示 `<data_dir>/sessions`。
    pub sessions_dir: Option<PathBuf>,
    /// 工作目录：系统提示、子 agent、内置工具都按它工作。
    pub cwd: PathBuf,
    /// 模型名，透传给 provider 与子 agent。
    pub model: String,
    /// provider 的 base url（由调用方构造 provider 时使用，这里只做记录）。
    pub base_url: Option<String>,
    /// provider 的 api key（同上，只做记录）。
    pub api_key: Option<String>,
    /// 覆盖默认系统提示；`None` 时由 prompt 插件渲染默认人格。
    pub system: Option<String>,
    /// preset 名；`None` 使用内置工具集。
    pub preset: Option<String>,
    /// 沙箱模式；`DangerFullAccess` 表示不装沙箱。
    pub sandbox: SandboxMode,
    /// 审批策略来源。
    pub approval: ApprovalMode,
    /// `Ask` 时要问的人；`None` 时用 [`DenyAll`] 兜底。
    pub approver: Option<Arc<dyn Approver>>,
    /// `Ask` 的超时。
    pub approval_timeout: Option<Duration>,
    /// 模型向用户提问的通道。
    pub asker: Option<SharedQuestionAsker>,
    /// 是否注册 `subagent` / `team` 工具。
    pub subagents: bool,
    /// 是否用异步委派工具替换同步 `subagent`：`spawn_agent` / `wait_agent` /
    /// `list_agents` / `send_message` / `interrupt_agent`（`team` 始终可用）。
    pub async_agents: bool,
    /// 是否读取 `<data_dir>/mcp.toml` 并连接 MCP server。
    pub mcp: bool,
    /// 压缩策略；`None` 关闭。
    pub compaction: Option<CompactionPolicy>,
    /// 工具结果裁剪策略。
    pub prune: PrunePolicy,
    /// 自动标题策略；`None` 关闭。
    pub auto_title: Option<TitlePolicy>,
    /// 每个新轮次是否以计划模式（只读）开始，直到调用 `exit_plan_mode`。
    pub plan_mode: bool,
    /// 子会话的 hooks 工厂；由 embedder 提供，让子 agent 的遥测落到同一账本。
    pub subagent_hooks: Option<drust_team::HooksFactory>,
    /// 每轮固定的附加上下文。
    pub turn_context: Option<String>,
    /// 已构造好的 provider；给了它就不看 provider_spec（实例优先）。
    pub provider: Option<Arc<dyn LlmProvider>>,
    /// 声明式的 provider 选择；没有现成实例时由装配阶段按它构造 provider。
    pub provider_spec: Option<ProviderSpec>,
    /// 当前会话 id；注册 subagent 工具时必须提供。
    pub session_id: Option<String>,
}

impl RuntimeConfig {
    /// 以数据目录为锚点创建一份保守的默认配置：内置工具、不开 subagents、
    /// MCP 打开、无沙箱、审批放行。
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            sessions_dir: None,
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            model: "deepseek-chat".to_string(),
            base_url: None,
            api_key: None,
            system: None,
            preset: None,
            sandbox: SandboxMode::DangerFullAccess,
            approval: ApprovalMode::Allow,
            approver: None,
            approval_timeout: Some(APPROVAL_TIMEOUT),
            asker: None,
            subagents: false,
            async_agents: false,
            mcp: true,
            compaction: None,
            prune: PrunePolicy::default(),
            auto_title: None,
            plan_mode: false,
            subagent_hooks: None,
            turn_context: None,
            provider: None,
            provider_spec: None,
            session_id: None,
        }
    }

    /// 会话目录：显式配置优先，否则落在数据目录下的 `sessions`。
    pub fn sessions_dir(&self) -> PathBuf {
        self.sessions_dir
            .clone()
            .unwrap_or_else(|| self.data_dir.join("sessions"))
    }

    /// 注入已构造好的 provider。
    pub fn with_provider(mut self, provider: Arc<dyn LlmProvider>) -> Self {
        self.provider = Some(provider);
        self
    }

    /// 注入声明式的 provider 选择；装配时按内置注册表构造 provider。
    pub fn with_provider_spec(mut self, spec: ProviderSpec) -> Self {
        self.provider_spec = Some(spec);
        self
    }

    /// 指定当前会话 id。
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// 把声明式的审批来源翻译成可执行的策略。
    ///
    /// `Ask` 没有 approver 时退化为 [`DenyAll`]：宁可拒绝，也不要因为漏配
    /// approver 而静默放行。
    pub fn approval_policy(&self) -> ApprovalPolicy {
        match self.approval {
            ApprovalMode::Allow => ApprovalPolicy::Allow,
            ApprovalMode::Deny => ApprovalPolicy::Deny,
            ApprovalMode::Ask => ApprovalPolicy::Ask {
                approver: self.approver.clone().unwrap_or_else(|| Arc::new(DenyAll)),
                timeout: self.approval_timeout,
            },
        }
    }
}

impl fmt::Debug for RuntimeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeConfig")
            .field("data_dir", &self.data_dir)
            .field("sessions_dir", &self.sessions_dir)
            .field("cwd", &self.cwd)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<hidden>"))
            .field("system", &self.system)
            .field("preset", &self.preset)
            .field("sandbox", &self.sandbox)
            .field("approval", &self.approval)
            .field("approver", &self.approver.is_some())
            .field("approval_timeout", &self.approval_timeout)
            .field("asker", &self.asker.is_some())
            .field("subagents", &self.subagents)
            .field("async_agents", &self.async_agents)
            .field("mcp", &self.mcp)
            .field("compaction", &self.compaction)
            .field("prune", &self.prune)
            .field("auto_title", &self.auto_title)
            .field("plan_mode", &self.plan_mode)
            .field("subagent_hooks", &self.subagent_hooks.is_some())
            .field("turn_context", &self.turn_context)
            .field(
                "provider",
                &self.provider.as_ref().map(|provider| provider.name()),
            )
            .field("provider_spec", &self.provider_spec)
            .field("session_id", &self.session_id)
            .finish()
    }
}

/// 装配运行时可能失败的所有原因。
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// 既没有注入 provider，也没有给 provider spec。
    #[error("missing llm provider: call RuntimeConfig::with_provider or with_provider_spec first")]
    MissingProvider,
    /// provider 构造失败（未知 kind、缺 api key、HTTP 客户端建不起来等）。
    #[error("provider failed: {0}")]
    Provider(#[from] LlmError),
    /// 开了 subagents 却没有给会话 id。
    #[error("missing session id: subagent tools need the current session id")]
    MissingSessionId,
    /// 会话 id 不是合法格式。
    #[error("invalid session id: {0}")]
    InvalidSessionId(String),
    /// preset 装载失败。
    #[error("preset failed: {0}")]
    Preset(String),
    /// MCP 配置或连接失败。
    #[error("mcp failed: {0}")]
    Mcp(String),
    /// 工具注册失败。
    #[error("tool registry failed: {0}")]
    Tools(#[from] ToolError),
    /// 沙箱创建失败。
    #[error("sandbox failed: {0}")]
    Sandbox(String),
    /// IO 失败。
    #[error("io failed: {0}")]
    Io(#[from] std::io::Error),
    /// kernel 装配失败（依赖缺失、环、重复插件等）。
    #[error("kernel failed: {0}")]
    Kernel(#[from] KernelError),
    /// kernel 服务表里缺少某个服务。
    #[error("kernel service missing: {service}")]
    MissingService {
        /// 缺失服务的类型名。
        service: &'static str,
    },
}
