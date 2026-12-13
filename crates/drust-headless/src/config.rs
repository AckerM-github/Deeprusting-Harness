//! Everything a headless run needs that is not a prompt.

use std::path::{Path, PathBuf};

use std::sync::Arc;
use std::time::Duration;

use drust_agent::{Approver, BudgetLimits, CompactionPolicy, DenyAll};
use drust_runtime::drust_sandbox::SandboxMode;
use drust_runtime::OutputMode;
use drust_runtime::ProviderSpec;

use crate::error::{HeadlessError, Result};

/// How a tool call that declares `requires_approval` is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalMode {
    /// Run the tool without asking.
    #[default]
    Allow,
    /// Refuse the call and record a failed tool result.
    Deny,
    /// Ask the embedder's approver. Without one the call is refused, so a
    /// missing UI fails closed instead of running the command silently.
    Ask,
}

/// How long an `Ask` approval waits for a human before it is treated as
/// unavailable.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);

/// Runtime configuration for one process.
#[derive(Clone)]
pub struct HeadlessConfig {
    /// Root data directory.
    pub data_dir: PathBuf,
    /// Provider registry kind, such as deepseek or anthropic.
    ///
    /// This is the only field that selects a wire format; everything else in
    /// the configuration is provider-neutral. See
    /// drust_runtime::default_provider_registry for the registered kinds.
    pub provider: String,
    /// Model id sent to the provider.
    pub model: String,
    /// Endpoint override; each provider kind has its own default.
    pub base_url: Option<String>,
    /// Bearer token.
    pub api_key: Option<String>,
    /// System prompt.
    pub system: Option<String>,
    /// Budget caps.
    pub limits: BudgetLimits,
    /// Output mode.
    pub mode: OutputMode,
    /// Compaction policy; none keeps the loop default.
    pub compaction: Option<CompactionPolicy>,
    /// Whether a new session gets an automatic title.
    ///
    /// Enabling this adds one model call after the first run of each session:
    /// it produces one short title and writes a `session.title` event. It is
    /// off by default so ordinary CLI commands do not pay for a request.
    pub auto_title: bool,
    /// How tools that want confirmation are treated.
    pub approval: ApprovalMode,
    /// Whether the delegation tools are registered.
    pub subagents: bool,
    /// Whether delegation is asynchronous: `spawn_agent` / `wait_agent` /
    /// `list_agents` / `send_message` / `interrupt_agent` instead of the
    /// blocking `subagent` tool (needs `subagents`).
    pub async_agents: bool,
    /// 每个新轮次以计划模式（只读）开始，直到模型调用 `exit_plan_mode`。
    pub plan_mode: bool,
    /// 目标轮次上限：模型设定 goal 后，headless 自动继续的轮数（0 关闭）。
    pub goal_rounds: u32,
    /// 每百万输入 token 的美元单价；`None` 用内置价目表。
    pub price_input: Option<f64>,
    /// 每百万输出 token 的美元单价；`None` 用内置价目表。
    pub price_output: Option<f64>,
    /// Whether `<data_dir>/mcp.toml` is loaded and its servers connected.
    pub mcp: bool,
    /// Preset to assemble the tool set from; none uses the built-in registry.
    pub preset: Option<String>,
    /// Who answers `ApprovalMode::Ask`. `None` means nobody, which refuses.
    pub approver: Option<Arc<dyn Approver>>,
    /// Who answers `ask_user_question`. `None` means nobody, so the tool
    /// fails closed with `question_unavailable`.
    pub asker: Option<Arc<dyn drust_agent::QuestionAsker>>,
    /// Whether每一轮前后对工作区做一次 git 快照，并把改动写成
    /// `workspace.changed` 事件（非 git 目录自动跳过）。
    pub workspace_diff: bool,
    /// OS-level confinement for every tool call.
    ///
    /// `danger-full-access` (the default) runs exactly as before; the other
    /// modes route commands through the platform sandbox and vet every path.
    pub sandbox: SandboxMode,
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
            .field("sandbox", &self.sandbox)
            .finish()
    }
}

impl HeadlessConfig {
    /// Build a configuration from the environment, with defaults for a local
    /// OpenAI-compatible server.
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
            sandbox: SandboxMode::DangerFullAccess,
        })
    }

    /// Session directory for this configuration.
    pub fn sessions_dir(&self) -> PathBuf {
        crate::paths::sessions_dir(&self.data_dir)
    }

    /// Path a new or existing session log would live at.
    pub fn session_path(&self, id: &drust_core::SessionId) -> PathBuf {
        self.sessions_dir().join(format!("{id}.jsonl"))
    }

    /// Build the declarative provider selection for this configuration.
    ///
    /// The kind comes from --provider / DRUST_PROVIDER; the registry decides
    /// which wire format that means. A local server usually has no key, so an
    /// empty key becomes a placeholder only when a base URL was given
    /// explicitly. Whether the kind is actually known is checked by check().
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

    /// The model used when the caller did not pick one.
    pub fn default_model(&self) -> &str {
        &self.model
    }

    /// Resolve the data directory, creating the session directory.
    pub fn prepare(&self) -> Result<PathBuf> {
        crate::paths::ensure_sessions_dir(&self.data_dir)
    }

    /// Path to the data directory, for messages.
    pub fn root(&self) -> &Path {
        &self.data_dir
    }

    /// The approval policy this configuration asks for.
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

    /// Who answers questions, when the embedder provides a UI for them.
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

    /// Same as [`Self::runtime_config`], with the session origin spelled out.
    ///
    /// Scheduled turns open a fresh session whose header must say
    /// `origin = schedule`, so the caller picks the origin instead of inheriting
    /// the headless default.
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
            subagent_hooks: None,
            subagent_progress: None,
            mcp: self.mcp,
            compaction: self.compaction,
            prune: drust_agent::PrunePolicy::default(),
            auto_title: self.auto_title.then(drust_agent::TitlePolicy::default),
            turn_context: None,
            provider: None,
            provider_spec: Some(provider),
            session_id: session.map(str::to_string),
            output: self.mode,
            observer: None,
            price_input: self.price_input,
            price_output: self.price_output,
            session_origin: origin,
        }
    }

    /// Reject a configuration with no reachable provider settings.
    ///
    /// The kind is validated against the built-in registry here, before any
    /// session file is created, so a typo like --provider openai fails fast
    /// with the list of known kinds instead of after a partial turn.
    pub fn check(&self) -> Result<()> {
        if self.base_url.is_none() && self.api_key.as_deref().unwrap_or("").is_empty() {
            return Err(HeadlessError::Provider(
                drust_runtime::drust_llm::LlmError::Protocol(
                    "missing API key: set DRUST_API_KEY or DRUST_BASE_URL".to_string(),
                ),
            ));
        }
        drust_runtime::default_provider_registry()
            .validate(&self.provider())
            .map_err(HeadlessError::Provider)?;
        Ok(())
    }
}
