//! headless 一次运行所需的全部配置：除了提示词以外的输入。
//!
//! 这里只保存声明，不执行任何动作；`HeadlessConfig::runtime_config` 把它翻译成
//! drust-runtime 的 [`RuntimeConfig`]，真正创建会话、工具、沙箱、遥测的动作全在
//! runtime 装配阶段。headless 与 runtime 的依赖方向是单向的，本文件不反向引用
//! runtime 的私有类型。

use std::path::{Path, PathBuf};

use std::sync::Arc;
use std::time::Duration;

use drust_agent::{Approver, BudgetLimits, CompactionPolicy, DenyAll};
use drust_runtime::drust_sandbox::SandboxMode;
use drust_runtime::OutputMode;
use drust_runtime::ProviderSpec;

use crate::error::{HeadlessError, Result};

/// 声明了 `requires_approval` 的工具调用怎么处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalMode {
    /// 直接执行，不询问。
    #[default]
    Allow,
    /// 拒绝调用，并记一条失败的 tool result（配对不变量不能破）。
    Deny,
    /// 询问 embedder 提供的 approver；没有 approver 时按拒绝处理——缺 UI 必须
    /// fail closed，绝不能静默执行命令。
    Ask,
}

/// `Ask` 等待人工答复的超时；超时按「无人可问」处理。
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);

/// 一个进程的运行时配置；字段都是声明，装配时才落地。
#[derive(Clone)]
pub struct HeadlessConfig {
    /// 数据根目录；sessions / traces / usage 都在它下面。
    pub data_dir: PathBuf,
    /// provider 注册表里的 kind，例如 deepseek 或 anthropic。
    ///
    /// 这是唯一决定 wire 协议的字段，其余配置都与 provider 无关；已注册的 kind
    /// 见 `drust_runtime::default_provider_registry`。
    pub provider: String,
    /// 发给 provider 的模型 id。
    pub model: String,
    /// 覆盖 provider 的默认端点；每个 kind 有自己的默认值。
    pub base_url: Option<String>,
    /// Bearer token；只用于构造 provider，不写进日志或 trace。
    pub api_key: Option<String>,
    /// 系统提示；`None` 时由 prompt 插件渲染默认人格。
    pub system: Option<String>,
    /// 预算上限。
    pub limits: BudgetLimits,
    /// 输出模式（text / json / quiet）。
    pub mode: OutputMode,
    /// 压缩策略；`None` 沿用 loop 的默认行为。
    pub compaction: Option<CompactionPolicy>,
    /// 新会话是否自动起标题。
    ///
    /// 打开后每个会话的首轮结束会多一次模型调用：生成一句短标题并写一条
    /// `session.title` 事件。默认关闭，免得普通 CLI 命令额外付一次请求钱。
    pub auto_title: bool,
    /// 需要确认的工具如何处理。
    pub approval: ApprovalMode,
    /// 是否注册委派（子 agent / team）工具。
    pub subagents: bool,
    /// 委派是否走异步工具：`spawn_agent` / `wait_agent` / `list_agents` /
    /// `send_message` / `interrupt_agent`，用来替代阻塞式 `subagent` 工具
    /// （需要同时打开 `subagents`）。
    pub async_agents: bool,
    /// 每个新轮次以计划模式（只读）开始，直到模型调用 `exit_plan_mode`。
    pub plan_mode: bool,
    /// 目标轮次上限：模型设定 goal 后，headless 自动继续的轮数（0 关闭）。
    pub goal_rounds: u32,
    /// 每百万输入 token 的美元单价；`None` 用内置价目表。
    pub price_input: Option<f64>,
    /// 每百万输出 token 的美元单价；`None` 用内置价目表。
    pub price_output: Option<f64>,
    /// 是否读取 `<data_dir>/mcp.toml` 并连接其中的 MCP server。
    pub mcp: bool,
    /// 用哪个 preset 组装工具集；`None` 用内置注册表。
    pub preset: Option<String>,
    /// 谁来回答 `ApprovalMode::Ask`；`None` 表示无人可问，即拒绝。
    pub approver: Option<Arc<dyn Approver>>,
    /// 谁来回答 `ask_user_question`；`None` 表示无人可问，工具以
    /// `question_unavailable` fail closed。
    pub asker: Option<Arc<dyn drust_agent::QuestionAsker>>,
    /// 每一轮前后是否对工作区做一次 git 快照，并把改动写成
    /// `workspace.changed` 事件（非 git 目录自动跳过）。
    pub workspace_diff: bool,
    /// 宿主是否请求 PTC：最终由 runtime-ptc 行装配，模型只能调 `run_code`，程序里
    /// 的工具调用再经宿主注册表执行。默认关闭，因为需要本机有 node。
    ///
    /// 这是宿主开关，不是能力实现：真正构造执行器与选择 CodeRunner 后端的是
    /// runtime 的 `runtime-ptc` 行；本字段为真时覆盖该行的 `enabled = false`。
    pub ptc: bool,
    /// 每次工具调用使用的 OS 级隔离。
    ///
    /// `danger-full-access`（默认）行为与过去完全一致；其它模式把命令交给平台
    /// 沙箱执行，并逐条校验路径。
    pub sandbox: SandboxMode,
    /// 宿主注入的工具调用策略总线；`None` 表示不加任何策略钩子。
    ///
    /// 总线只作用于本宿主装配的顶层 agent loop；子 agent 用哪条总线由 runtime
    /// 装配时决定，调用方不要在这里替子代理接线。
    pub event_bus: Option<Arc<drust_agent::EventBus>>,
}

impl std::fmt::Debug for HeadlessConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessConfig")
            .field("data_dir", &self.data_dir)
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("system", &self.system)
            .field("limits", &self.limits)
            .field("mode", &self.mode)
            .field("compaction", &self.compaction)
            .field("auto_title", &self.auto_title)
            .field("approval", &self.approval)
            .field("subagents", &self.subagents)
            .field("async_agents", &self.async_agents)
            .field("plan_mode", &self.plan_mode)
            .field("goal_rounds", &self.goal_rounds)
            .field("price_input", &self.price_input)
            .field("price_output", &self.price_output)
            .field("mcp", &self.mcp)
            .field("preset", &self.preset)
            .field("approver", &self.approver.as_ref().map(|_| "<approver>"))
            .field("asker", &self.asker.as_ref().map(|_| "<asker>"))
            .field("workspace_diff", &self.workspace_diff)
            .field("ptc", &self.ptc)
            .field("sandbox", &self.sandbox)
            .field(
                "event_bus",
                &self
                    .event_bus
                    .as_ref()
                    .map(|bus| format!("{} handlers", bus.len())),
            )
            .finish()
    }
}

impl HeadlessConfig {
    /// 从环境变量构造配置；默认值面向本机的 OpenAI 兼容 server。
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            data_dir: crate::paths::data_dir()?,
            provider: std::env::var("DRUST_PROVIDER").unwrap_or_else(|_| "deepseek".to_string()),
            model: std::env::var("DRUST_MODEL").unwrap_or_else(|_| "deepseek-chat".to_string()),
            base_url: std::env::var("DRUST_BASE_URL").ok(),
            api_key: std::env::var("DRUST_API_KEY").ok(),
            system: None,
            limits: BudgetLimits::default(),
            mode: OutputMode::Text,
            compaction: None,
            auto_title: false,
            approval: ApprovalMode::Allow,
            subagents: true,
            async_agents: false,
            plan_mode: false,
            goal_rounds: 1,
            price_input: None,
            price_output: None,
            mcp: true,
            preset: None,
            approver: None,
            asker: None,
            workspace_diff: true,
            ptc: false,
            sandbox: SandboxMode::DangerFullAccess,
            event_bus: None,
        })
    }

    /// 本配置的会话目录。
    pub fn sessions_dir(&self) -> PathBuf {
        crate::paths::sessions_dir(&self.data_dir)
    }

    /// 新会话或已有会话日志的落盘路径。
    pub fn session_path(&self, id: &drust_core::SessionId) -> PathBuf {
        self.sessions_dir().join(format!("{id}.jsonl"))
    }

    /// 为本配置构造声明式的 provider 选择。
    ///
    /// kind 来自 --provider / DRUST_PROVIDER，具体走哪种 wire 由注册表决定。本机
    /// server 通常没有 key，所以只有显式给了 base URL 时，空 key 才替换成占位符；
    /// kind 是否真的已注册由 `check` 负责校验。
    pub fn provider(&self) -> ProviderSpec {
        let mut spec = ProviderSpec::new(self.provider.trim(), self.model.clone());
        if let Some(url) = &self.base_url {
            spec = spec.with_base_url(url.clone());
            let key = self.api_key.clone().unwrap_or_default();
            spec = spec.with_api_key(if key.is_empty() {
                "not-needed".to_string()
            } else {
                key
            });
        } else if let Some(key) = self.api_key.clone() {
            spec = spec.with_api_key(key);
        }
        spec
    }

    /// 调用方未指定模型时使用的模型。
    pub fn default_model(&self) -> &str {
        &self.model
    }

    /// 解析数据目录并确保会话目录存在。
    pub fn prepare(&self) -> Result<PathBuf> {
        crate::paths::ensure_sessions_dir(&self.data_dir)
    }

    /// 数据目录路径，供提示信息展示。
    pub fn root(&self) -> &Path {
        &self.data_dir
    }

    /// 本配置要求的审批策略。
    pub fn approval_policy(&self) -> drust_agent::ApprovalPolicy {
        match self.approval {
            ApprovalMode::Allow => drust_agent::ApprovalPolicy::Allow,
            ApprovalMode::Deny => drust_agent::ApprovalPolicy::Deny,
            ApprovalMode::Ask => drust_agent::ApprovalPolicy::Ask {
                approver: self.approver.clone().unwrap_or_else(|| Arc::new(DenyAll)),
                timeout: Some(APPROVAL_TIMEOUT),
            },
        }
    }

    /// 有 UI 时由 embedder 提供的问题回答通道。
    pub fn question_asker(&self) -> Option<Arc<dyn drust_agent::QuestionAsker>> {
        self.asker.clone()
    }

    /// 把 headless 配置映射成运行时配置，交给 `Runtime::build` 装配。
    ///
    /// 这里只做字段搬运与命名空间转换；会话的创建与打开、工具集合、MCP、子
    /// agent、沙箱、提示词与遥测全部由 drust-runtime 的插件决定，headless 不
    /// 再重复这些决策。
    pub fn runtime_config(
        &self,
        provider: ProviderSpec,
        session: Option<&str>,
    ) -> drust_runtime::RuntimeConfig {
        self.runtime_config_with_origin(
            provider,
            session,
            drust_runtime::drust_session::Origin::Headless,
        )
    }

    /// 与 [`Self::runtime_config`] 相同，但会话来源由调用方显式指定。
    ///
    /// 定时任务打开的会话 header 必须写 `origin = schedule`，所以来源不能继承
    /// headless 的默认值。
    pub fn runtime_config_with_origin(
        &self,
        provider: ProviderSpec,
        session: Option<&str>,
        origin: drust_runtime::drust_session::Origin,
    ) -> drust_runtime::RuntimeConfig {
        drust_runtime::RuntimeConfig {
            data_dir: self.data_dir.clone(),
            sessions_dir: Some(self.sessions_dir()),
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            model: self.model.clone(),
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            system: self.system.clone(),
            preset: self.preset.clone(),
            sandbox: self.sandbox.clone(),
            approval: match self.approval {
                ApprovalMode::Allow => drust_runtime::ApprovalMode::Allow,
                ApprovalMode::Deny => drust_runtime::ApprovalMode::Deny,
                ApprovalMode::Ask => drust_runtime::ApprovalMode::Ask,
            },
            approver: self.approver.clone(),
            approval_timeout: Some(APPROVAL_TIMEOUT),
            asker: self.asker.clone(),
            subagents: self.subagents,
            async_agents: self.async_agents,
            plan_mode: self.plan_mode,
            limits: self.limits,
            ptc: self.ptc,
            ptc_backend: None,
            ptc_runners: None,
            goal_rounds: self.goal_rounds,
            agent_factory: None,
            team_service: None,
            schedule_service: None,
            subagent_hooks: None,
            subagent_progress: None,
            mcp: self.mcp,
            workspace_diff: self.workspace_diff,
            compaction: self.compaction,
            prune: drust_agent::PrunePolicy::default(),
            auto_title: self.auto_title.then(drust_agent::TitlePolicy::default),
            turn_context: None,
            event_bus: self.event_bus.clone(),
            provider: None,
            provider_spec: Some(provider),
            provider_registry: None,
            session_id: session.map(str::to_string),
            output: self.mode,
            observer: None,
            price_input: self.price_input,
            price_output: self.price_output,
            session_origin: origin,
        }
    }

    /// 拒绝没有可用 provider 配置的输入。
    ///
    /// 在任何会话文件创建之前先对内置注册表校验 kind：像 --provider openai 这种
    /// 拼写错误会立刻失败并列出已知 kind，而不是跑到半轮才报错。
    ///
    /// 凭据是否齐全也交给各 adapter 的工厂判断：它们知道自己的厂商变量
    /// （DEEPSEEK_API_KEY / ANTHROPIC_API_KEY / OPENAI_API_KEY）以及 DRUST_API_KEY 回退，
    /// headless 只认 DRUST_API_KEY 会把「只用厂商变量」的合法配置提前拒掉。
    pub fn check(&self) -> Result<()> {
        let registry = drust_runtime::default_provider_registry();
        // 有 base_url 时允许无 key（本地 llama.cpp 之类）；真正的凭据检查
        // 交给工厂，它才知道厂商变量与 DRUST_API_KEY 的回退顺序。
        if self.base_url.is_some() {
            registry
                .validate(&self.provider())
                .map_err(HeadlessError::Provider)?;
        } else {
            registry
                .build(&self.provider())
                .map(|_| ())
                .map_err(HeadlessError::Provider)?;
        }
        Ok(())
    }
}
