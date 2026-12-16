//! 运行时配置与错误类型。
//!
//! 这是 headless 与 runtime 之间唯一的配置边界：headless 依赖 runtime，方向
//! 不能反，所以这里不引用 `HeadlessConfig`，而是自己定义一份等价的声明。

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use drust_agent::{
    AgentFactory, AgentLoopFactory, ApprovalPolicy, Approver, BudgetLimits, CompactionPolicy,
    DenyAll, InterceptorRegistry, PrunePolicy, RunHooks, SharedQuestionAsker, TitlePolicy,
};
use drust_kernel::{BundleError, KernelError};
use drust_llm::{LlmError, LlmProvider, ProviderRegistry, ProviderSpec};
use drust_sandbox::SandboxMode;
use drust_session::{Origin, SessionError};
use drust_tools::ToolError;
use serde::Deserialize;

use crate::session::SessionStore;

/// 审批询问的默认超时，与 headless 的 `APPROVAL_TIMEOUT` 一致。
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);

/// 审批策略的声明式来源。
///
/// 真正可执行的是 [`drust_agent::ApprovalPolicy`]；这里只表达「用哪一档」，
/// 因为 approver 的构造（可能是 CLI 的交互式实现）不属于 runtime 的职责。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    /// 不询问，直接放行。
    #[default]
    Allow,
    /// 不询问，直接拒绝。
    Deny,
    /// 询问 approver；没有 approver 时按拒绝处理。
    Ask,
}

/// 输出的呈现方式：文本、逐行 JSON 或静默。
///
/// 这是唯一一处 runtime 知道「怎么展示」的地方，headless 把它原样转发给
/// 调用方；装配时它被 telemetry 插件行用来构造 [`crate::OutputHooks`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    /// 边跑边把文本写到 stdout。
    #[default]
    Text,
    /// 每行一个 JSON 事件。
    Json,
    /// 什么都不打印。
    Quiet,
}

/// 沙箱后端选择。
///
/// `Auto` 按平台选（Windows 用受限令牌 + Job Object，其它平台用路径守卫）；
/// `PathGuard` / `Windows` 由 `runtime-sandbox` 行显式指定。无论选哪个后端，
/// 构造失败或平台不支持都会返回错误，绝不静默降级为无沙箱。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxBackend {
    /// 按平台自动选择。
    #[default]
    Auto,
    /// 纯路径守卫：只做路径策略检查，拒绝启动子进程。
    PathGuard,
    /// Windows 受限令牌 + Job Object；非 Windows 平台会明确报错。
    Windows,
}

/// 装配一个 [`crate::Runtime`] 所需的全部输入。
///
/// 所有字段都是声明；真正创建沙箱、注册工具、连接 MCP 的动作发生在
/// [`crate::Runtime::build`] 里，由对应插件完成。
#[derive(Clone)]
pub struct RuntimeConfig {
    /// 数据目录；`mcp.toml` 与默认 sessions 目录都在它下面。
    pub data_dir: PathBuf,
    /// 会话目录；`None` 表示 `<data_dir>/sessions`。
    pub sessions_dir: Option<PathBuf>,
    /// 工作目录：系统提示、子 agent、内置工具都按它工作。
    pub cwd: PathBuf,
    /// 默认模型名：provider 行/注入实例未指定模型时使用；实际生效的 provider 标签
    /// 与模型由 `runtime-provider` 提供的 `ModelInfoService` 传播。
    pub model: String,
    /// provider 的 base url（由调用方构造 provider 时使用，这里只做记录）。
    pub base_url: Option<String>,
    /// provider 的 api key（同上，只做记录）。
    pub api_key: Option<String>,
    /// 覆盖默认系统提示；`None` 时由 prompt 插件渲染默认人格。
    pub system: Option<String>,
    /// preset 名；`None` 时装配层回落到内置的 `standard`。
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
    /// `list_agent` / `send_message` / `interrupt_agent`（`team` 始终可用）。
    pub async_agents: bool,
    /// 是否读取 `<data_dir>/mcp.toml` 并连接 MCP server。
    pub mcp: bool,
    /// 宿主长期持有的 MCP 宿主；由 `HostServices` 注入，`runtime-mcp` 行复用
    /// 连接并按本次工具表重新注册工具。行/配置关闭 MCP 时不使用。
    pub mcp_service: Option<crate::mcp::McpService>,
    /// 是否在每个 turn 前后记录工作区改动（`workspace.changed`）。
    ///
    /// 由 runtime-workspace 行提供服务；行配置 `workspace_diff` 可覆盖它。
    pub workspace_diff: bool,
    /// 压缩策略；`None` 关闭。
    pub compaction: Option<CompactionPolicy>,
    /// 工具结果裁剪策略。
    pub prune: PrunePolicy,
    /// 自动标题策略；`None` 关闭。
    pub auto_title: Option<TitlePolicy>,
    /// 每个新轮次是否以计划模式（只读）开始，直到调用 `exit_plan_mode`。
    pub plan_mode: bool,
    /// 单轮预算上限；由 runtime-agent 插件装配进循环。
    pub limits: BudgetLimits,
    /// 宿主是否请求 PTC：默认关闭（B19），由 `runtime-ptc` 行装配执行器与
    /// `run_code` 工具表；为真时即使行配置 `enabled = false` 也会启用。
    pub ptc: bool,
    /// PTC 的 CodeRunner 后端名；`None` 时由 `runtime-ptc` 行决定（默认 `node`）。
    ///
    /// 行里的 `backend` 优先于这里的值；两者都没写时用内置的 `node`。
    pub ptc_backend: Option<String>,
    /// PTC 的 CodeRunner 后端注册表；`None` 时用只含 `node` 的内置注册表。
    ///
    /// 只在 `runtime-ptc` 启用时才被查询；关闭时不会构造任何 runner 或探测 node。
    /// 嵌入方/测试可注入注册表来替换或新增后端。
    pub ptc_runners: Option<drust_ptc::CodeRunnerRegistry>,
    /// 目标轮次上限：模型设定 goal 后自动继续的轮数（0/1 表示不续跑）。
    pub goal_rounds: u32,
    /// 可替换的 agent 实现工厂；`None` 时用生产默认实现 [AgentLoopFactory]。
    ///
    /// 替换发生在装配期（编译期选定的实现），不做运行中热换；子代理与主循环
    /// 共用同一个工厂。
    pub agent_factory: Option<Arc<dyn AgentFactory>>,
    /// 可注入的团队服务（同一会话的后续轮次共用同一份子代理表）；
    /// `None` 时由 runtime-team 插件为本轮新建一份，不跨 runtime 共享。
    pub team_service: Option<drust_team::TeamService>,
    /// 注入的循环内拦截器注册表；`None` 时由 runtime-interceptors 行提供空注册表。
    ///
    /// 行存在时以行服务（它已持有这份注册表）为准；删掉该行时这里注入的注册表
    /// 仍会传给 AgentLoop，作为嵌入/测试的显式覆写。
    pub interceptors: Option<Arc<InterceptorRegistry>>,
    /// 可注入的调度服务（宿主已在进程级持有同一份调度引擎时传入）。
    ///
    /// `None` 时由 runtime-schedule 行按 [RuntimeConfig::data_dir] 新建一份；注入
    /// 用于测试固定时钟，或让同一进程的多个 runtime 共享同一张任务表。
    pub schedule_service: Option<drust_schedule::ScheduleService>,
    /// 子会话的 hooks 工厂；由 embedder 提供，让子 agent 的遥测落到同一账本。
    pub subagent_hooks: Option<drust_team::HooksFactory>,
    /// 子代理进行中进度的会话级总线；None 表示没人观察（只留终态日志）。
    ///
    /// 有值时，异步委派运行时会把每个子代理的瞬时进度转发进这条总线，父会话
    /// 据此在子代理运行期间展示工具与文本。总线不落日志。
    pub subagent_progress: Option<drust_team::ProgressTx>,
    /// 每轮固定的附加上下文。
    pub turn_context: Option<String>,
    /// 工具调用事件总线；`Some` 时父 agent 与它派出的子 agent 都会先问它
    /// （veto 在审批之后、执行之前）。`None` 表示没有 hook，行为不变。
    pub event_bus: Option<Arc<drust_agent::EventBus>>,
    /// 已构造好的 provider；给了它就不看 provider_spec（实例优先）。
    pub provider: Option<Arc<dyn LlmProvider>>,
    /// 与注入 provider 配套的模型元信息（宿主 `HostServices` 复用时的 provider
    /// 标签与模型名）；`None` 时回退到 provider 名与 [RuntimeConfig::model]。
    pub model_info: Option<crate::plugin::ModelInfoService>,
    /// 声明式的 provider 选择；没有现成实例时由装配阶段按候选表构造 provider。
    pub provider_spec: Option<ProviderSpec>,
    /// provider 候选注册表；`None` 时使用内置候选（由 `drust-llm-catalog` 注册）。
    ///
    /// 注入后整表替换内置候选，不与内置表合并：宿主或测试可以只带自定义
    /// provider，预设行的 `kind` 只在这张表里解析。
    pub provider_registry: Option<ProviderRegistry>,
    /// 当前会话 id；`None` 时装配阶段新建会话，`Some` 时打开已有会话。
    pub session_id: Option<String>,
    /// 可注入的会话存储；`Some` 时 `runtime-session` 行直接使用它，优先于行内
    /// `backend` 配置。用于宿主/测试共享内存存储或替换存储实现。
    pub session_store: Option<Arc<dyn SessionStore>>,
    /// 输出的呈现方式。
    pub output: OutputMode,
    /// 调用方额外的观察者；与遥测一起 fan-out，`None` 时只走遥测。
    pub observer: Option<Arc<dyn RunHooks>>,
    /// 输入 token 的每百万美元单价；`None` 用内置价目表。
    pub price_input: Option<f64>,
    /// 输出 token 的每百万美元单价；`None` 用内置价目表。
    pub price_output: Option<f64>,
    /// 新建会话时写进 header 的来源。
    pub session_origin: Origin,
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
            mcp_service: None,
            workspace_diff: true,
            compaction: None,
            prune: PrunePolicy::default(),
            auto_title: None,
            plan_mode: false,
            limits: BudgetLimits::default(),
            ptc: false,
            ptc_backend: None,
            ptc_runners: None,
            goal_rounds: 1,
            agent_factory: None,
            team_service: None,
            interceptors: None,
            schedule_service: None,
            subagent_hooks: None,
            subagent_progress: None,
            turn_context: None,
            event_bus: None,
            provider: None,
            model_info: None,
            provider_spec: None,
            provider_registry: None,
            session_id: None,
            session_store: None,
            output: OutputMode::default(),
            observer: None,
            price_input: None,
            price_output: None,
            session_origin: Origin::Headless,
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

    /// 注入声明式的 provider 选择；装配时按候选注册表构造 provider。
    pub fn with_provider_spec(mut self, spec: ProviderSpec) -> Self {
        self.provider_spec = Some(spec);
        self
    }

    /// 注入 provider 候选注册表；整表替换内置候选。
    ///
    /// 预设行与 `--provider` 声明的 kind 都在候选表里解析；新增 provider 只需
    /// 实现工厂并注册进候选表，不改 runtime 装配逻辑。
    pub fn with_provider_registry(mut self, registry: ProviderRegistry) -> Self {
        self.provider_registry = Some(registry);
        self
    }

    /// 生效的 provider 候选表：注入优先，否则用内置候选注册表。
    pub fn provider_candidates(&self) -> ProviderRegistry {
        self.provider_registry
            .clone()
            .unwrap_or_else(drust_llm_catalog::default_provider_registry)
    }

    /// 指定当前会话 id。
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// 注入会话存储；优先于 `runtime-session` 行配置的后端选择。
    pub fn with_session_store(mut self, store: Arc<dyn SessionStore>) -> Self {
        self.session_store = Some(store);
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

    /// 生效的 agent 实现工厂：注入优先，否则用生产默认实现。
    pub fn agent_factory(&self) -> Arc<dyn AgentFactory> {
        self.agent_factory
            .clone()
            .unwrap_or_else(|| Arc::new(AgentLoopFactory))
    }

    /// 注入一份循环内拦截器注册表（与 runtime-interceptors 行的服务共用同一份）。
    pub fn with_interceptors(mut self, registry: Arc<InterceptorRegistry>) -> Self {
        self.interceptors = Some(registry);
        self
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
            .field("mcp_service", &self.mcp_service.is_some())
            .field("workspace_diff", &self.workspace_diff)
            .field("compaction", &self.compaction)
            .field("prune", &self.prune)
            .field("auto_title", &self.auto_title)
            .field("plan_mode", &self.plan_mode)
            .field("limits", &self.limits)
            .field("ptc", &self.ptc)
            .field("ptc_backend", &self.ptc_backend)
            .field(
                "ptc_runners",
                &self
                    .ptc_runners
                    .as_ref()
                    .map(drust_ptc::CodeRunnerRegistry::kinds),
            )
            .field("goal_rounds", &self.goal_rounds)
            .field("agent_factory", &self.agent_factory.is_some())
            .field("team_service", &self.team_service.is_some())
            .field(
                "interceptors",
                &self.interceptors.as_ref().map(|registry| registry.ids()),
            )
            .field("schedule_service", &self.schedule_service.is_some())
            .field("subagent_hooks", &self.subagent_hooks.is_some())
            .field("subagent_progress", &self.subagent_progress.is_some())
            .field("turn_context", &self.turn_context)
            .field(
                "provider",
                &self.provider.as_ref().map(|provider| provider.name()),
            )
            .field("model_info", &self.model_info)
            .field("provider_spec", &self.provider_spec)
            .field(
                "provider_registry",
                &self.provider_registry.as_ref().map(ProviderRegistry::kinds),
            )
            .field("session_id", &self.session_id)
            .field("session_store", &self.session_store.is_some())
            .field("output", &self.output)
            .field("observer", &self.observer.is_some())
            .field("price_input", &self.price_input)
            .field("price_output", &self.price_output)
            .field("session_origin", &self.session_origin)
            .finish()
    }
}

/// 装配运行时可能失败的所有原因。
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// 既没有注入 provider，也没有给 provider spec，provider 行也没有配置 kind。
    #[error(
        "missing llm provider: call RuntimeConfig::with_provider or with_provider_spec, or set a kind on the runtime-provider row"
    )]
    MissingProvider,
    /// provider 构造失败（未知 kind、缺 api key、HTTP 客户端建不起来等）。
    #[error("provider failed: {0}")]
    Provider(#[from] LlmError),
    /// 会话 id 不是合法格式。
    #[error("invalid session id: {0}")]
    InvalidSessionId(String),
    /// 指定的会话不存在（或指向的文件不在 sessions 目录下）。
    #[error("unknown session: {0}")]
    UnknownSession(String),
    /// 会话写入器已经被取走；一次装配只携带一个写入器。
    #[error("session writer is missing: the runtime was already consumed")]
    MissingSessionWriter,
    /// 会话日志读写失败。
    #[error("session failed: {0}")]
    Session(#[from] SessionError),
    /// 装配层的 bundle 合并或插件查找失败。
    #[error("bundle failed: {0}")]
    Bundle(#[from] BundleError),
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
    /// kernel 装配失败，且已定位到用户层预设文件里的具体行。
    #[error("kernel failed: {failure} ({}:{line})", path.display())]
    KernelAt {
        /// 原始装配错误。
        failure: Box<KernelError>,
        /// 肇事插件所在文件。
        path: PathBuf,
        /// 1 基行号。
        line: usize,
    },
    /// kernel 服务表里缺少某个服务。
    #[error("kernel service missing: {service} (needed by the {row} capability)")]
    MissingService {
        /// 缺失服务的类型名。
        service: &'static str,
        /// 哪个能力行需要它；报错时能直接指向预设文件里该删/该加的那一行。
        row: &'static str,
    },
    /// 某个 runtime 插件行的配置无法解析。
    #[error("plugin {plugin} config is invalid: {message}")]
    Config {
        /// 出错的插件 id。
        plugin: String,
        /// 具体的解析错误。
        message: String,
    },
    /// 某个 runtime 插件没有提供配置 schema：插件页无法展示/编辑它，按契约拒绝装配。
    #[error("runtime plugin {plugin} exposes no config schema")]
    MissingSchema {
        /// 没有 schema 的 runtime 插件 id。
        plugin: String,
    },
    /// agent loop 运行失败。
    #[error("agent failed: {0}")]
    Agent(#[from] drust_agent::AgentError),
}
