//! One headless turn end to end: pick a session, build the stack, run.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

use drust_agent::{AgentLoop, RunHooks};
use drust_core::{now_ms, SessionId};
use drust_llm::LlmProvider;
use drust_session::{Origin, RunStatus, SessionHeader, SessionWriter};

use crate::config::HeadlessConfig;
use crate::error::{HeadlessError, Result};
use crate::hooks::{FanoutHooks, OutputHooks};
use crate::session_store;
use crate::stream::{StreamHooks, TurnEvent};
use crate::telemetry::TelemetryHooks;

/// The persona the loop gets when the caller did not supply a system prompt.
const DEFAULT_PERSONA: &str = "你是 DeepRusting，一个用 Rust 写的编码 agent。\
你可以读文件、改文件、列目录、跑命令。\
先看清事实再动手；改完要验证；不确定就说不确定。";

/// What one headless turn produced.
#[derive(Debug, Clone)]
pub struct TurnOutcome {
    /// Session the turn belongs to.
    pub session_id: String,
    /// Run id.
    pub run_id: String,
    /// Terminal status.
    pub status: RunStatus,
    /// Why the turn stopped.
    pub reason: String,
    /// Final assistant text.
    pub text: String,
    /// Model calls.
    pub steps: u32,
    /// Tool calls.
    pub tool_calls: u32,
    /// Prompt tokens.
    pub input_tokens: u64,
    /// Completion tokens.
    pub output_tokens: u64,
    /// Wall-clock milliseconds.
    pub wall_ms: u64,
    /// Where the log lives.
    pub session_path: String,
}

impl TurnOutcome {
    /// One line for a terminal.
    pub fn summary(&self) -> String {
        format!(
            "{} steps={} tools={} tokens={}/{} {}ms session={}",
            status_name(self.status),
            self.steps,
            self.tool_calls,
            self.input_tokens,
            self.output_tokens,
            self.wall_ms,
            self.session_id
        )
    }

    /// Machine-readable form.
    pub fn to_json(&self) -> serde_json::Value {
        json!({
            "type": "turn",
            "session_id": self.session_id,
            "run_id": self.run_id,
            "status": status_name(self.status),
            "reason": self.reason,
            "text": self.text,
            "steps": self.steps,
            "tool_calls": self.tool_calls,
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "wall_ms": self.wall_ms,
            "session_path": self.session_path,
        })
    }
}

/// A handle a caller keeps so it can stop the turn it started.
///
/// The loop owns the actual flag; this is bound to it just before the run
/// begins, which is why it can be created before the session exists.
#[derive(Clone, Default)]
pub struct CancelToken {
    flag: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

impl CancelToken {
    /// An unbound token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Point the token at a loop's flag.
    pub fn bind(&self, flag: Arc<AtomicBool>) {
        if let Ok(mut slot) = self.flag.lock() {
            *slot = Some(flag);
        }
    }

    /// Ask the running turn to stop. Returns whether a run was attached.
    pub fn cancel(&self) -> bool {
        let Some(flag) = self.flag.lock().ok().and_then(|slot| slot.clone()) else {
            return false;
        };
        flag.store(true, Ordering::SeqCst);
        true
    }

    /// Whether a run is currently attached.
    pub fn is_bound(&self) -> bool {
        self.flag.lock().is_ok_and(|slot| slot.is_some())
    }
}

/// Run a single turn, creating the session when none is named.
pub async fn run_turn(
    config: &HeadlessConfig,
    prompt: &str,
    session: Option<&str>,
) -> Result<TurnOutcome> {
    run_turn_with(config, prompt, session, None).await
}

/// Run a single turn with an extra observer alongside telemetry.
pub async fn run_turn_with(
    config: &HeadlessConfig,
    prompt: &str,
    session: Option<&str>,
    observer: Option<Arc<dyn RunHooks>>,
) -> Result<TurnOutcome> {
    check(config, Some(prompt), session)?;
    let mut writer = open_writer(config, session)?;
    let agent = build_agent(config, writer.session_id().as_str(), observer).await?;
    let result = agent.run(&mut writer, prompt).await?;
    Ok(outcome(&writer, result))
}

/// Run a turn and stream what happens to a channel.
///
/// The terminal event is emitted here rather than by the loop, because only the
/// caller of the run knows how the run ended.
pub async fn run_turn_streaming(
    config: &HeadlessConfig,
    prompt: &str,
    session: Option<&str>,
    tx: UnboundedSender<TurnEvent>,
    cancel: CancelToken,
) -> Result<TurnOutcome> {
    check(config, Some(prompt), session)?;
    let mut writer = open_writer(config, session)?;
    let stream = Arc::new(StreamHooks::new(writer.session_id().as_str(), tx));
    let observer: Arc<dyn RunHooks> = stream.clone();
    let agent = build_agent(config, writer.session_id().as_str(), Some(observer)).await?;
    cancel.bind(agent.cancel_handle());
    match agent.run(&mut writer, prompt).await {
        Ok(result) => {
            stream.finished(result.status, &result.final_text, &result.reason);
            Ok(outcome(&writer, result))
        }
        Err(err) => {
            stream.failed(err.to_string());
            Err(err.into())
        }
    }
}

/// A session id is checked before anything else so a typo is reported as a
/// typo and not as an unrelated provider problem.
fn check(config: &HeadlessConfig, prompt: Option<&str>, session: Option<&str>) -> Result<()> {
    if let Some(id) = session {
        check_session_id(id)?;
    }
    config.check()?;
    if let Some(prompt) = prompt {
        if prompt.trim().is_empty() {
            return Err(HeadlessError::BadUsage(
                "a run requires a non-empty prompt".to_string(),
            ));
        }
    }
    Ok(())
}

fn check_session_id(id: &str) -> Result<()> {
    SessionId::parse(id).map_err(|_| HeadlessError::InvalidSessionId(id.to_string()))?;
    Ok(())
}

/// Continue the unfinished run of an existing session, without a new prompt.
pub async fn resume_turn(config: &HeadlessConfig, session: &str) -> Result<TurnOutcome> {
    resume_turn_with(config, session, None).await
}

/// Continue an unfinished run with an extra observer.
pub async fn resume_turn_with(
    config: &HeadlessConfig,
    session: &str,
    observer: Option<Arc<dyn RunHooks>>,
) -> Result<TurnOutcome> {
    check(config, None, Some(session))?;
    let mut writer = open_writer(config, Some(session))?;
    let agent = build_agent(config, writer.session_id().as_str(), observer).await?;
    let result = agent.resume(&mut writer).await?;
    Ok(outcome(&writer, result))
}

fn open_writer(config: &HeadlessConfig, session: Option<&str>) -> Result<SessionWriter> {
    let dir = config.prepare()?;
    match session {
        Some(id) => {
            let (parsed, _path) = session_store::session_path(&config.data_dir, id)?;
            Ok(SessionWriter::open(&dir, parsed)?)
        }
        None => {
            let header = SessionHeader::new(
                SessionId::new(),
                now_ms(),
                std::env::current_dir()?.display().to_string(),
                "standard",
                Origin::Headless,
            );
            Ok(SessionWriter::create(&dir, header)?)
        }
    }
}

/// Assemble the fallback system prompt: persona, local time, working directory,
/// then every `AGENTS.md` found from the working directory upwards.
fn default_system() -> String {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let now = drust_core::now_ms();
    let tz = crate::tz::local_offset_minutes();
    let context = drust_prompt::PromptContext {
        cwd: &cwd,
        now: drust_prompt::TimeParts::from_unix_ms(now, tz),
        persona: Some(DEFAULT_PERSONA),
        extra: &[],
    };
    drust_prompt::PromptBuilder::new()
        .with_context(&context)
        .discover_instructions(&cwd)
        .render()
}

async fn build_agent(
    config: &HeadlessConfig,
    session_id: &str,
    observer: Option<Arc<dyn RunHooks>>,
) -> Result<AgentLoop> {
    let mut tools = base_tools(config)?;
    let provider = Arc::new(config.provider()?);
    let model = config.default_model().to_string();
    let provider_dyn: Arc<dyn LlmProvider> = provider.clone();
    extend_tools(config, session_id, &provider_dyn, &model, &mut tools).await?;
    let telemetry: Arc<dyn RunHooks> = Arc::new(TelemetryHooks::new(
        OutputHooks::new(config.mode),
        &config.data_dir,
        session_id,
        provider.name().to_string(),
        model.clone(),
    ));
    let mut sinks: Vec<Arc<dyn RunHooks>> = vec![telemetry];
    if let Some(observer) = observer {
        sinks.push(observer);
    }
    let hooks: Arc<dyn RunHooks> = Arc::new(FanoutHooks::new(sinks));
    let system = config.system.clone().or_else(|| Some(default_system()));
    let mut agent = AgentLoop::new(provider, model, tools)
        .with_system(system)
        .with_limits(config.limits)
        .with_hooks(hooks);
    if let Some(policy) = config.compaction {
        agent = agent.with_compaction(policy);
    }
    if config.auto_title {
        agent = agent.with_auto_title(drust_agent::TitlePolicy::default());
    }
    agent = agent.with_approval(config.approval_policy());
    if let Some(sandbox) = build_sandbox(&config.sandbox)? {
        agent = agent.with_sandbox(sandbox);
    }
    Ok(agent)
}

/// Build the OS sandbox, unless the mode is fully permissive.
///
/// Full access keeps the unconfined spawn path, so the default behaves exactly
/// as it did before sandboxing existed.
fn build_sandbox(
    mode: &drust_sandbox::SandboxMode,
) -> Result<Option<Arc<dyn drust_sandbox::Sandbox>>> {
    if matches!(mode, drust_sandbox::SandboxMode::DangerFullAccess) {
        return Ok(None);
    }
    let sandbox = drust_sandbox_windows::WindowsSandbox::new(mode.clone())
        .map_err(|err| HeadlessError::BadUsage(format!("sandbox: {err}")))?;
    Ok(Some(Arc::new(sandbox)))
}

/// The base registry: a preset's tools, or the built-in four.
///
/// Loading the preset is the first thing a run does that can fail, so a typo in
/// `--preset` is reported as a preset error rather than as a missing API key.
fn base_tools(config: &HeadlessConfig) -> Result<drust_tools::Registry> {
    match &config.preset {
        Some(name) => Ok(drust_presets::load(Some(&config.data_dir), name)
            .map_err(|err| HeadlessError::Preset(err.to_string()))?
            .tools()),
        None => Ok(drust_tools_builtin::builtin_registry()?),
    }
}

/// Add MCP servers and the subagent tool on top of a base registry.
///
/// The subagent tool is registered last and receives a snapshot of the registry
/// taken before it existed, so a subagent can use every ordinary tool but can
/// never spawn another subagent.
async fn extend_tools(
    config: &HeadlessConfig,
    session_id: &str,
    provider: &Arc<dyn LlmProvider>,
    model: &str,
    tools: &mut drust_tools::Registry,
) -> Result<()> {
    if config.mcp {
        let path = config.data_dir.join("mcp.toml");
        if path.exists() {
            let text = std::fs::read_to_string(&path)?;
            let settings = drust_mcp::McpSettings::parse(&text)
                .map_err(|err| HeadlessError::Mcp(format!("{}: {err}", path.display())))?;
            drust_mcp::connect_all(&settings, tools)
                .await
                .map_err(|err| HeadlessError::Mcp(format!("{}: {err}", path.display())))?;
        }
    }
    if config.subagents {
        let parent = SessionId::parse(session_id)
            .map_err(|_| HeadlessError::InvalidSessionId(session_id.to_string()))?;
        let mut host = drust_team::SubagentHost::new(
            provider.clone(),
            model.to_string(),
            tools.clone(),
            config.sessions_dir(),
        )
        .with_max_depth(2)
        // A child must be confined and gated exactly like its parent;
        // otherwise a sandboxed turn could escape through delegation.
        .with_approval(config.approval_policy());
        if let Some(sandbox) = build_sandbox(&config.sandbox)? {
            host = host.with_sandbox(sandbox);
        }
        let host = Arc::new(host);
        let info = drust_team::ParentInfo {
            session_id: parent,
            depth: 0,
            cwd: std::env::current_dir()?,
        };
        tools.register(host.tool(info.clone()))?;
        tools.register(host.team_tool(info))?;
    }
    Ok(())
}

fn outcome(writer: &SessionWriter, result: drust_agent::RunResult) -> TurnOutcome {
    TurnOutcome {
        session_id: writer.session_id().to_string(),
        run_id: result.run_id.to_string(),
        status: result.status,
        reason: reason_name(&result.reason),
        text: result.final_text,
        steps: result.steps,
        tool_calls: result.tool_calls,
        input_tokens: result.usage.input_tokens,
        output_tokens: result.usage.output_tokens,
        wall_ms: result.usage.wall_ms,
        session_path: writer.path().display().to_string(),
    }
}

fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

fn reason_name(reason: &drust_session::TurnReason) -> String {
    match reason {
        drust_session::TurnReason::Completed => "completed".to_string(),
        drust_session::TurnReason::Aborted { by, message } => match message {
            Some(message) => format!("aborted ({by:?}): {message}"),
            None => format!("aborted ({by:?})"),
        },
        drust_session::TurnReason::Error { message, code } => match code {
            Some(code) => format!("error ({code}): {message}"),
            None => format!("error: {message}"),
        },
        drust_session::TurnReason::MaxSteps { limit } => format!("max_steps ({limit})"),
        drust_session::TurnReason::MaxTokens { limit } => match limit {
            Some(limit) => format!("max_tokens ({limit})"),
            None => "max_tokens".to_string(),
        },
        drust_session::TurnReason::Blocked { message } => format!("blocked: {message}"),
    }
}
