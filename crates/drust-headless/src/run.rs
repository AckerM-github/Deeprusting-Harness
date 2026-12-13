//! headless 单轮 turn 的完整链路：选会话 → 装配运行时 → 跑 agent loop → 收尾。
//!
//! 本文件只做编排：模型调用、工具执行、事件格式都属下层；这里拿到的每个配置项与
//! 观察者都原样下传，不做能力决策。
//!
//! 关键不变量：会话事件只由 loop 与 runtime 写，headless 不重写日志；流式路径的
//! 终止事件由本文件补发，因为只有 run 的调用方知道这一轮是怎么结束的。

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

/// 一轮 headless turn 的产出，供 CLI 的文本/JSON 输出直接使用。
#[derive(Debug, Clone)]
pub struct TurnOutcome {
    /// 本轮所属的会话 id。
    pub session_id: String,
    /// 本轮 run 的 id（日志里的 run_id）。
    pub run_id: String,
    /// 终止状态。
    pub status: RunStatus,
    /// 停止原因，已格式化成可读文本。
    pub reason: String,
    /// 最后一次 assistant 的文本。
    pub text: String,
    /// 模型调用次数。
    pub steps: u32,
    /// 工具调用次数。
    pub tool_calls: u32,
    /// 输入（prompt）token 数。
    pub input_tokens: u64,
    /// 输出（completion）token 数。
    pub output_tokens: u64,
    /// 墙钟耗时，毫秒。
    pub wall_ms: u64,
    /// 会话日志的路径。
    pub session_path: String,
}

impl TurnOutcome {
    /// 给终端看的一行摘要。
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

    /// 机器可读形式；`type` 字段固定为 `turn`，CLI 的 JSON 模式依赖它。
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

/// 调用方持有的取消句柄，用来停掉自己启动的 turn。
///
/// 真正的标志位归 loop 所有；句柄在 run 真正开始前才 bind 上去，因此可以在会话
/// 创建之前就构造好并交给上层（例如 HTTP handler），那时 cancel 只是空操作。
#[derive(Clone, Default)]
pub struct CancelToken {
    flag: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

impl CancelToken {
    /// 尚未绑定任何 run 的句柄。
    pub fn new() -> Self {
        Self::default()
    }

    /// 把句柄指向 loop 的取消标志位。
    ///
    /// 锁中毒时静默放弃：中毒只说明别处 panic 过，取消标志不是关键状态，
    /// 不值得在这里再 panic 一次把错误传播得更远。
    pub fn bind(&self, flag: Arc<AtomicBool>) {
        if let Ok(mut slot) = self.flag.lock() {
            *slot = Some(flag);
        }
    }

    /// 请求停掉正在跑的 turn；返回当时是否有 run 挂在句柄上。
    ///
    /// 返回 `false` 只表示“还没有可停的 run”，不是错误。
    pub fn cancel(&self) -> bool {
        let Some(flag) = self.flag.lock().ok().and_then(|slot| slot.clone()) else {
            return false;
        };
        flag.store(true, Ordering::SeqCst);
        true
    }

    /// 当前是否已经绑定了 run。
    pub fn is_bound(&self) -> bool {
        self.flag.lock().is_ok_and(|slot| slot.is_some())
    }
}

/// 跑单轮：给了 session 就续写该会话，否则新建会话。
///
/// # Errors
///
/// 配置非法、会话 id 非法、provider/工具/MCP 装配失败或 loop 失败时返回错误，
/// 会话日志里可能已经留下部分事件。
pub async fn run_turn(
    config: &HeadlessConfig,
    prompt: &str,
    session: Option<&str>,
) -> Result<TurnOutcome> {
    run_turn_with(config, prompt, session, None).await
}

/// 与 [`run_turn`] 相同，但额外挂一个观察者（例如嵌入式 UI 的事件桥）。
///
/// 观察者与 runtime 自带的遥测 hooks 会被合成一条链，双方各自收到一次事件。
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

/// 跑单轮，并把过程事件流式发到 channel。
///
/// 终止事件在这里补发而不是由 loop 发：只有 run 的调用方知道整轮是怎么结束的
/// （包括没走到 loop 正常返回的情况）。
pub async fn run_turn_streaming(
    config: &HeadlessConfig,
    prompt: &str,
    session: Option<&str>,
    tx: UnboundedSender<TurnEvent>,
    cancel: CancelToken,
) -> Result<TurnOutcome> {
    check(config, Some(prompt), session)?;
    // 每轮一条独立总线：本轮派生的子 agent 把实时进度广播进来，下面的 pump 再把
    // 它转成 turn 事件。日志里只保留最终的 task.state 效果，这里的进度一律不落盘。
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
    // turn 已结束，但子 agent 可能活得更久；留着 pump 只会往没人读的 channel 里
    // 继续灌事件，所以收尾前直接 abort。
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

/// 跑一次由定时任务触发的 turn。
///
/// 会话是全新的，header 里写 `origin = schedule`；日志第一条是 `schedule.fired`，
/// 让后来的读者知道这条 prompt 不是用户敲的。其余流程与普通 turn 完全一致，
/// 包括 workspace diff。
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

/// 监视进程工作目录的变化；配置关闭时返回 disabled，非 git 目录也只是记录为空，
/// 两者都不算错误。
fn workspace_watch(config: &HeadlessConfig) -> WorkspaceWatch {
    if !config.workspace_diff {
        return WorkspaceWatch::disabled();
    }
    let root = std::env::current_dir().unwrap_or_else(|_| config.data_dir.clone());
    WorkspaceWatch::new(root)
}

/// 先校验会话 id，再校验配置：这样拼错的 id 会报成 InvalidSessionId，而不是被
/// 后面的 provider 装配错误盖住。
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

// 只校验 id 的格式；会话是否存在交给 runtime 打开时判断，避免两处重复查磁盘。
fn check_session_id(id: &str) -> Result<()> {
    SessionId::parse(id).map_err(|_| HeadlessError::InvalidSessionId(id.to_string()))?;
    Ok(())
}

/// 不带新 prompt，续跑已有会话里未完成的 run。
///
/// # Errors
///
/// 会话不存在、没有可续的 run 或 loop 失败时返回错误。
pub async fn resume_turn(config: &HeadlessConfig, session: &str) -> Result<TurnOutcome> {
    resume_turn_with(config, session, None).await
}

/// 与 [`resume_turn`] 相同，但额外挂一个观察者。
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
    // PTC 模式下模型只看到 `run_code`：工具表换成只含它的注册表，执行器换成
    // PTC，程序里的每次工具调用再由宿主按原注册表执行（仍受审批与沙箱约束）。
    let (tools, ptc_executor) = if config.ptc {
        let executor = Arc::new(
            drust_ptc::PtcExecutor::new(
                Arc::new(drust_ptc::NodeRunner::new()),
                runtime.tools.clone(),
                std::time::Duration::from_secs(120),
            )
            .allow_all_registered(),
        );
        let registry = executor.registry();
        (
            registry,
            Some(executor as Arc<dyn drust_agent::ToolExecutor>),
        )
    } else {
        (runtime.tools.clone(), None)
    };
    let mut agent = AgentLoop::new(runtime.provider.clone(), config.default_model(), tools)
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
    if let Some(executor) = ptc_executor {
        agent = agent.with_executor(executor);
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

// 把 writer 与 agent 结果摊平成对外结构；字段名与 JSON 输出保持一致，改名会直接
// 破坏按这些键解析的调用方脚本。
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

// 这些字面量就是 JSON/text 输出的取值，属对外契约；改成别的拼写会破坏消费方。
fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

// 停止原因压成一行方便展示；保留 error code 与 limit 数值，脚本可据此判断
// 是失败、被拦截还是撞到上限。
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
