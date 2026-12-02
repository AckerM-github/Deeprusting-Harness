//! Everything a headless run needs that is not a prompt.

use std::path::{Path, PathBuf};

use std::sync::Arc;
use std::time::Duration;

use drust_agent::{Approver, BudgetLimits, CompactionPolicy, DenyAll};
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
    /// Model id sent to the provider.
    pub model: String,
    /// OpenAI-compatible base URL.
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
    /// Whether the `subagent` tool is registered.
    pub subagents: bool,
    /// Whether `<data_dir>/mcp.toml` is loaded and its servers connected.
    pub mcp: bool,
    /// Preset to assemble the tool set from; none uses the built-in registry.
    pub preset: Option<String>,
    /// Who answers `ApprovalMode::Ask`. `None` means nobody, which refuses.
    pub approver: Option<Arc<dyn Approver>>,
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
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("system", &self.system)
            .field("limits", &self.limits)
            .field("mode", &self.mode)
            .field("compaction", &self.compaction)
            .field("auto_title", &self.auto_title)
            .field("approval", &self.approval)
            .field("subagents", &self.subagents)
            .field("mcp", &self.mcp)
            .field("preset", &self.preset)
            .field("approver", &self.approver.as_ref().map(|_| "<approver>"))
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
            mcp: true,
            preset: None,
            approver: None,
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

    /// Build the provider. A local server usually has no key, so an empty key
    /// becomes a placeholder only when a base URL was given explicitly.
    pub fn provider(&self) -> Result<drust_llm_openai::OpenAiProvider> {
        let mut config =
            drust_llm_openai::OpenAiConfig::deepseek(self.api_key.clone().unwrap_or_default());
        if let Some(url) = &self.base_url {
            config.base_url = url.clone();
            if config.api_key.is_empty() {
                config.api_key = "not-needed".to_string();
            }
        }
        config.model = self.model.clone();
        Ok(drust_llm_openai::OpenAiProvider::new(config)?)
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

    /// Reject a configuration with no reachable provider settings.
    pub fn check(&self) -> Result<()> {
        if self.base_url.is_none() && self.api_key.as_deref().unwrap_or("").is_empty() {
            return Err(HeadlessError::Provider(drust_llm::LlmError::Protocol(
                "missing API key: set DRUST_API_KEY or DRUST_BASE_URL".to_string(),
            )));
        }
        Ok(())
    }
}
