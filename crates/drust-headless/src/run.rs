//! One headless turn end to end: pick a session, build the stack, run.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

use drust_agent::{AgentLoop, RunHooks};
use drust_core::SessionId;
use drust_runtime::drust_session::{
    EventIds, EventKind, GoalState, Origin, RunStatus, ScheduleFiredData, SessionWriter, TurnReason,
};
use drust_runtime::{FanoutHooks, WorkspaceWatch};

use crate::config::HeadlessConfig;
use crate::error::{HeadlessError, Result};
use crate::stream::{StreamHooks, TurnEvent};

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
    let mut runtime = build_runtime(config, session, observer.clone()).await?;
    let mut writer = runtime.take_session_writer().map_err(runtime_error)?;
    let hooks = runtime.hooks().or(observer);
    let agent = build_agent(config, &runtime, hooks);
    let mut watch = workspace_watch(config);
    let result = agent.run(&mut writer, prompt).await?;
    watch.record(&mut writer)?;
    let result = drive_goal(config, &runtime, &agent, &mut writer, &mut watch, result).await?;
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
    // One bus per turn: a child spawned by this turn relays its live progress
    // into it, and the pump below turns that into turn events. The log keeps
    // only terminal task.state effects; nothing here is ever persisted.
    let (bus, mut progress_events) =
        tokio::sync::broadcast::channel::<drust_runtime::drust_team::AgentProgress>(128);
    let mut runtime = build_runtime_with_bus(config, session, None, Some(bus)).await?;
    let mut writer = runtime.take_session_writer().map_err(runtime_error)?;
    let progress_tx = tx.clone();
    let stream = Arc::new(StreamHooks::new(writer.session_id().as_str(), tx));
    let progress_pump = tokio::spawn(async move {
        loop {
            match progress_events.recv().await {
                Ok(progress) => {
                    let _ = progress_tx.send(TurnEvent::from_agent_progress(&progress));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                    let _ = progress_tx.send(TurnEvent::Error {
                        message: format!("subagent progress lagged by {missed}"),
                    });
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let observer: Arc<dyn RunHooks> = stream.clone();
    let hooks = combine_hooks(runtime.hooks(), Some(observer));
    let agent = build_agent(config, &runtime, hooks);
    cancel.bind(agent.cancel_handle());
    let mut watch = workspace_watch(config);
    let first = agent.run(&mut writer, prompt).await;
    let result = match first {
        Ok(result) => {
            watch.record(&mut writer)?;
            drive_goal(config, &runtime, &agent, &mut writer, &mut watch, result).await
        }
        Err(err) => Err(err.into()),
    };
    // The turn is over; a child that outlives it must not keep feeding events
    // to a channel nobody reads.
    progress_pump.abort();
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

/// Run one turn that a schedule fired.
///
/// The session is fresh and its header says `origin = schedule`; the log opens
/// with a `schedule.fired` record so a later reader can tell why the user never
/// typed this prompt. Everything else is the ordinary turn path, including the
/// workspace diff.
pub async fn run_scheduled_turn(
    config: &HeadlessConfig,
    prompt: &str,
    schedule: &str,
    scheduled_for: i64,
    missed: u32,
) -> Result<TurnOutcome> {
    check(config, Some(prompt), None)?;
    let runtime_config =
        config.runtime_config_with_origin(config.provider(), None, Origin::Schedule);
    let mut runtime = drust_runtime::Runtime::build(&runtime_config)
        .await
        .map_err(runtime_error)?;
    let mut writer = runtime.take_session_writer().map_err(runtime_error)?;
    writer.append(
        EventIds::default(),
        EventKind::ScheduleFired(ScheduleFiredData {
            schedule: schedule.to_string(),
            scheduled_for,
            missed,
        }),
    )?;
    let hooks = runtime.hooks();
    let agent = build_agent(config, &runtime, hooks);
    let mut watch = workspace_watch(config);
    let result = agent.run(&mut writer, prompt).await?;
    watch.record(&mut writer)?;
    let result = drive_goal(config, &runtime, &agent, &mut writer, &mut watch, result).await?;
    Ok(outcome(&writer, result))
}

/// Watch the process working directory; a non-git cwd or a disabled config
/// simply records nothing.
fn workspace_watch(config: &HeadlessConfig) -> WorkspaceWatch {
    if !config.workspace_diff {
        return WorkspaceWatch::disabled();
    }
    let root = std::env::current_dir().unwrap_or_else(|_| config.data_dir.clone());
    WorkspaceWatch::new(root)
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
    let mut runtime = build_runtime(config, Some(session), observer.clone()).await?;
    let mut writer = runtime.take_session_writer().map_err(runtime_error)?;
    let hooks = runtime.hooks().or(observer);
    let agent = build_agent(config, &runtime, hooks);
    let mut watch = workspace_watch(config);
    let result = agent.resume(&mut writer).await?;
    watch.record(&mut writer)?;
    Ok(outcome(&writer, result))
}

/// 装配一次 turn 需要的整套运行时：会话、插件与内核服务都在这里就位。
///
/// 会话的创建/打开、工具集合、MCP、子 agent、沙箱、审批、提示词与遥测全部由
/// runtime 的插件装配；headless 只提供配置与一个额外的观察者。
async fn build_runtime(
    config: &HeadlessConfig,
    session: Option<&str>,
    observer: Option<Arc<dyn RunHooks>>,
) -> Result<drust_runtime::Runtime> {
    build_runtime_with_bus(config, session, observer, None).await
}

/// 与 [build_runtime] 相同，另外把子代理进度总线装进运行时配置。
async fn build_runtime_with_bus(
    config: &HeadlessConfig,
    session: Option<&str>,
    observer: Option<Arc<dyn RunHooks>>,
    subagent_progress: Option<drust_runtime::drust_team::ProgressTx>,
) -> Result<drust_runtime::Runtime> {
    let mut runtime_config = config.runtime_config(config.provider(), session);
    runtime_config.observer = observer;
    runtime_config.subagent_progress = subagent_progress;
    drust_runtime::Runtime::build(&runtime_config)
        .await
        .map_err(runtime_error)
}

/// 把 runtime 自带的 hooks 与调用方的观察者合成一条链。
///
/// 没有遥测行时 runtime 不产生 hooks，此时观察者单独生效；两者都有时每个事件
/// 只各收到一次。
fn combine_hooks(
    runtime_hooks: Option<Arc<dyn RunHooks>>,
    observer: Option<Arc<dyn RunHooks>>,
) -> Option<Arc<dyn RunHooks>> {
    match (runtime_hooks, observer) {
        (Some(runtime_hooks), Some(observer)) => {
            Some(Arc::new(FanoutHooks::new(vec![runtime_hooks, observer])))
        }
        (Some(hooks), None) => Some(hooks),
        (None, Some(hooks)) => Some(hooks),
        (None, None) => None,
    }
}

/// 目标驱动：模型用 `goal` 工具设定目标后，自动继续若干轮。
///
/// 每轮都是一次真实 turn（日志里有 run.started 与 user.message），提示词说明
/// 这是自动继续，避免把合成提示误当成用户的新指令。
async fn drive_goal(
    config: &HeadlessConfig,
    runtime: &drust_runtime::Runtime,
    agent: &AgentLoop,
    writer: &mut SessionWriter,
    watch: &mut WorkspaceWatch,
    mut result: drust_agent::RunResult,
) -> Result<drust_agent::RunResult> {
    let max_rounds = config.goal_rounds;
    let mut rounds = 1u32;
    while rounds < max_rounds && result.status == RunStatus::Completed {
        let Some(goal) = active_goal(config, runtime, writer)? else {
            break;
        };
        rounds += 1;
        let prompt = continuation_prompt(&goal, rounds, max_rounds);
        result = agent.run(writer, &prompt).await?;
        watch.record(writer)?;
    }
    Ok(result)
}

/// 当前轮之后仍然有效的目标；没有目标或已暂停/完成时返回 `None`。
fn active_goal(
    config: &HeadlessConfig,
    runtime: &drust_runtime::Runtime,
    writer: &SessionWriter,
) -> Result<Option<GoalState>> {
    let loaded = runtime
        .session
        .read(&config.data_dir, writer.session_id())
        .map_err(runtime_error)?;
    let view = runtime.session.fold(&loaded.header, &loaded.events);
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
/// 除 `AgentLoop` 的 `with_*` 落位之外，工具集合、MCP、子 agent、沙箱、
/// 审批与提示词全部来自 runtime 的插件装配；这里只把运行时结果按
/// `AgentLoop` 要求的顺序摆好，不再做任何能力决策。
fn build_agent(
    config: &HeadlessConfig,
    runtime: &drust_runtime::Runtime,
    hooks: Option<Arc<dyn RunHooks>>,
) -> AgentLoop {
    let mut agent = AgentLoop::new(
        runtime.provider.clone(),
        config.default_model(),
        runtime.tools.clone(),
    )
    .with_system(runtime.system.clone())
    .with_limits(config.limits)
    .with_turn_context(runtime.turn_context.clone().unwrap_or_default())
    .with_approval(runtime.approval.clone())
    .with_prune_policy(runtime.prune);
    if let Some(hooks) = hooks {
        agent = agent.with_hooks(hooks);
    }
    if config.plan_mode {
        agent = agent.with_plan_mode(true);
    }
    if let Some(policy) = runtime.compaction {
        agent = agent.with_compaction(policy);
    }
    if let Some(title) = runtime.auto_title {
        agent = agent.with_auto_title(title);
    }
    if let Some(sandbox) = runtime.sandbox.clone() {
        agent = agent.with_sandbox(sandbox);
    }
    if let Some(asker) = runtime.asker.clone() {
        agent = agent.with_question_asker(asker);
    }
    agent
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
        RuntimeError::Session(error) => HeadlessError::Session(error),
        RuntimeError::UnknownSession(id) => HeadlessError::UnknownSession(id),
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

fn reason_name(reason: &TurnReason) -> String {
    match reason {
        TurnReason::Completed => "completed".to_string(),
        TurnReason::Aborted { by, message } => match message {
            Some(message) => format!("aborted ({by:?}): {message}"),
            None => format!("aborted ({by:?})"),
        },
        TurnReason::Error { message, code } => match code {
            Some(code) => format!("error ({code}): {message}"),
            None => format!("error: {message}"),
        },
        TurnReason::MaxSteps { limit } => format!("max_steps ({limit})"),
        TurnReason::MaxTokens { limit } => match limit {
            Some(limit) => format!("max_tokens ({limit})"),
            None => "max_tokens".to_string(),
        },
        TurnReason::Blocked { message } => format!("blocked: {message}"),
    }
}
