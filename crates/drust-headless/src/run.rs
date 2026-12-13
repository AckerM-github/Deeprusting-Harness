//! One headless turn end to end: pick a session, build the stack, run.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

use drust_agent::{AgentLoop, RunHooks};
use drust_core::{now_ms, SessionId};
use drust_session::{fold, read_session, GoalState};
use drust_session::{
    EventIds, EventKind, ModelSelectedData, Origin, RunStatus, SessionHeader, SessionWriter,
};

use crate::config::HeadlessConfig;
use crate::error::{HeadlessError, Result};
use crate::hooks::{FanoutHooks, OutputHooks};
use crate::session_store;
use crate::stream::{StreamHooks, TurnEvent};
use crate::telemetry::TelemetryHooks;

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
    let result = drive_goal(config, &agent, &mut writer, result).await?;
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
    let first = agent.run(&mut writer, prompt).await;
    let result = match first {
        Ok(result) => drive_goal(config, &agent, &mut writer, result).await,
        Err(err) => Err(err.into()),
    };
    match result {
        Ok(result) => {
            stream.finished(result.status, &result.final_text, &result.reason);
            Ok(outcome(&writer, result))
        }
        Err(err) => {
            stream.failed(err.to_string());
            Err(err)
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
            let mut writer = SessionWriter::create(&dir, header)?;
            // 新会话把这次选中的 wire 记进日志：只记 kind 与 model，key 不上盘。
            writer.append(
                EventIds::default(),
                EventKind::ModelSelected(ModelSelectedData {
                    provider: config.provider.trim().to_string(),
                    model: config.default_model().to_string(),
                }),
            )?;
            Ok(writer)
        }
    }
}

/// 目标驱动：模型用 `goal` 工具设定目标后，自动继续若干轮。
///
/// 每轮都是一次真实 turn（日志里有 run.started 与 user.message），提示词说明
/// 这是自动继续，避免把合成提示误当成用户的新指令。
async fn drive_goal(
    config: &HeadlessConfig,
    agent: &AgentLoop,
    writer: &mut SessionWriter,
    mut result: drust_agent::RunResult,
) -> Result<drust_agent::RunResult> {
    let max_rounds = config.goal_rounds;
    let mut rounds = 1u32;
    while rounds < max_rounds && result.status == RunStatus::Completed {
        let Some(goal) = active_goal(writer)? else {
            break;
        };
        rounds += 1;
        let prompt = continuation_prompt(&goal, rounds, max_rounds);
        result = agent.run(writer, &prompt).await?;
    }
    Ok(result)
}

/// 当前轮之后仍然有效的目标；没有目标或已暂停/完成时返回 `None`。
fn active_goal(writer: &SessionWriter) -> Result<Option<GoalState>> {
    let Some(dir) = writer.path().parent() else {
        return Ok(None);
    };
    let loaded = read_session(dir, writer.session_id().clone())?;
    let view = fold(&loaded.header, &loaded.events);
    Ok(view.state.goal.filter(|goal| goal.status == "active"))
}

/// 自动继续的提示词：带轮次与目标原文，明确这是继续而不是新任务。
fn continuation_prompt(goal: &GoalState, round: u32, max_rounds: u32) -> String {
    format!(
        "（自动继续 {round}/{max_rounds}）当前目标：{}\n继续推进这个目标；完成后用 goal 工具标记完成，若无法继续就停下并说明原因。",
        goal.objective
    )
}

/// 装配一次 turn 需要的整套 agent。
///
/// 除 provider 的构造与 `AgentLoop` 的 `with_*` 落位之外，工具集合、MCP、
/// 子 agent、沙箱、审批与提示词全部由 `drust_runtime::assemble` 的插件装配；
/// 这里只负责把运行时结果按 `AgentLoop` 要求的顺序摆好，不再做任何能力决策。
async fn build_agent(
    config: &HeadlessConfig,
    session_id: &str,
    observer: Option<Arc<dyn RunHooks>>,
) -> Result<AgentLoop> {
    let model = config.default_model().to_string();
    let runtime_config = config.runtime_config(config.provider(), session_id);
    let runtime = drust_runtime::assemble(&runtime_config)
        .await
        .map_err(runtime_error)?;
    let provider_name = runtime.provider.name().to_string();
    let telemetry: Arc<dyn RunHooks> = Arc::new(
        TelemetryHooks::new(
            OutputHooks::new(config.mode),
            &config.data_dir,
            session_id,
            provider_name,
            model.clone(),
        )
        .with_price(config.price_table()),
    );
    let mut sinks: Vec<Arc<dyn RunHooks>> = vec![telemetry];
    if let Some(observer) = observer {
        sinks.push(observer);
    }
    let hooks: Arc<dyn RunHooks> = Arc::new(FanoutHooks::new(sinks));
    let mut agent = AgentLoop::new(runtime.provider, model, runtime.tools)
        .with_system(runtime.system)
        .with_limits(config.limits)
        .with_hooks(hooks)
        .with_turn_context(runtime.turn_context.unwrap_or_default())
        .with_approval(runtime.approval)
        .with_prune_policy(runtime.prune);
    if config.plan_mode {
        agent = agent.with_plan_mode(true);
    }
    if let Some(policy) = runtime.compaction {
        agent = agent.with_compaction(policy);
    }
    if let Some(title) = runtime.auto_title {
        agent = agent.with_auto_title(title);
    }
    if let Some(sandbox) = runtime.sandbox {
        agent = agent.with_sandbox(sandbox);
    }
    if let Some(asker) = runtime.asker {
        agent = agent.with_question_asker(asker);
    }
    Ok(agent)
}

/// 把运行时错误映射回 headless 的错误分类，让调用方看到的错误类别保持不变。
fn runtime_error(error: drust_runtime::RuntimeError) -> HeadlessError {
    use drust_runtime::RuntimeError;
    match error {
        RuntimeError::Preset(message) => HeadlessError::Preset(message),
        RuntimeError::Provider(error) => HeadlessError::Provider(error),
        RuntimeError::Mcp(message) => HeadlessError::Mcp(message),
        RuntimeError::Tools(error) => HeadlessError::Tools(error),
        RuntimeError::Io(error) => HeadlessError::Io(error),
        RuntimeError::Sandbox(message) => HeadlessError::BadUsage(format!("sandbox: {message}")),
        RuntimeError::InvalidSessionId(id) => HeadlessError::InvalidSessionId(id),
        other => HeadlessError::BadUsage(format!("runtime: {other}")),
    }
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
