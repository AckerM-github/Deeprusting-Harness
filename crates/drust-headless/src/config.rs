//! Everything a headless run needs that is not a prompt.

use std::path::{Path, PathBuf};

use std::sync::Arc;
use std::time::Duration;

use drust_agent::{Approver, BudgetLimits, CompactionPolicy, DenyAll};
use drust_llm::ProviderSpec;
use drust_sandbox::SandboxMode;

use crate::error::{HeadlessError, Result};

/// How much of the run to print.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    /// Assistant text only.
    Text,
    /// One JSON object per line, including deltas.
    Json,
    /// Nothing; the caller prints whatever it wants.
    Quiet,
}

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

    /// 把 headless 配置映射成运行时配置，交给 `drust_runtime::assemble` 装配。
    ///
    /// 这里只做字段搬运与命名空间转换；工具集合、MCP、子 agent、沙箱与提示词
    /// 全部由 drust-runtime 的插件决定，headless 不再重复这些决策。
    pub fn runtime_config(
        &self,
        provider: ProviderSpec,
        session_id: &str,
    ) -> drust_runtime::RuntimeConfig {
        // 子会话各建一份遥测 hooks：同一账本、按父会话归因，计价表与父会话一致。
        let data_dir = self.data_dir.clone();
        let mode = self.mode;
        let parent = session_id.to_string();
        // provider 名字与注册表 kind 一致，所以遥测里的 provider 就是 --provider 的值。
        let provider_name = provider.kind.clone();
        let model = self.model.clone();
        let price = self.price_table();
        let subagent_hooks: drust_runtime::HooksFactory =
            Arc::new(move |child: &drust_core::SessionId| {
                let hooks = crate::telemetry::TelemetryHooks::new(
                    crate::hooks::OutputHooks::new(mode),
                    &data_dir,
                    child.to_string(),
                    provider_name.clone(),
                    model.clone(),
                )
                .with_price(price.clone())
                .with_parent_session(parent.clone());
                Arc::new(hooks) as Arc<dyn drust_agent::RunHooks>
            });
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
            subagent_hooks: Some(subagent_hooks),
            mcp: self.mcp,
            compaction: self.compaction,
            prune: drust_agent::PrunePolicy::default(),
            auto_title: self.auto_title.then(drust_agent::TitlePolicy::default),
            turn_context: None,
            provider: None,
            provider_spec: Some(provider),
            session_id: Some(session_id.to_string()),
        }
    }

    /// 价目表：内置表，再用 `--price-in` / `--price-out` 覆盖当前模型的单价。
    ///
    /// 只给一边时，另一边沿用内置表在该模型上的值；两边都不给则完全用内置表。
    pub fn price_table(&self) -> drust_telemetry::PriceTable {
        let mut table = drust_telemetry::builtin();
        let builtin = table.lookup(&self.model);
        if self.price_input.is_some() || self.price_output.is_some() {
            let input = self
                .price_input
                .or_else(|| builtin.as_ref().map(|price| price.input_per_million))
                .unwrap_or(0.0);
            let output = self
                .price_output
                .or_else(|| builtin.as_ref().map(|price| price.output_per_million))
                .unwrap_or(0.0);
            table.insert(
                &self.model,
                drust_telemetry::Price {
                    input_per_million: input,
                    output_per_million: output,
                },
            );
        }
        table
    }

    /// Reject a configuration with no reachable provider settings.
    ///
    /// The kind is validated against the built-in registry here, before any
    /// session file is created, so a typo like --provider openai fails fast
    /// with the list of known kinds instead of after a partial turn.
    pub fn check(&self) -> Result<()> {
        if self.base_url.is_none() && self.api_key.as_deref().unwrap_or("").is_empty() {
            return Err(HeadlessError::Provider(drust_llm::LlmError::Protocol(
                "missing API key: set DRUST_API_KEY or DRUST_BASE_URL".to_string(),
            )));
        }
        drust_runtime::default_provider_registry()
            .validate(&self.provider())
            .map_err(HeadlessError::Provider)?;
        Ok(())
    }
}
