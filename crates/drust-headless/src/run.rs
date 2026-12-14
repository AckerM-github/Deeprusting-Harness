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

use drust_agent::{Agent, RunHooks};
use drust_core::SessionId;
use drust_runtime::drust_session::{
    EventIds, EventKind, GoalState, Origin, RunStatus, ScheduleFiredData, SessionWriter, TurnReason,
};
use drust_runtime::{OutputMode, WorkspaceWatch};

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
    let agent = runtime.agent.0.clone();
    let mut watch = workspace_watch(&runtime, &writer);
    let result = agent.run(&mut writer, prompt).await;
    // 失败/中止的轮次也要留下工作区改动，否则卡片只在成功的轮次出现。
    if result.is_err() {
        record_workspace_best_effort(&mut watch, &mut writer);
    }
    let result = result?;
    record_workspace(&mut watch, &mut writer)?;
    let result = drive_goal(
        config,
        &runtime,
        agent.as_ref(),
        &mut writer,
        &mut watch,
        result,
    )
    .await?;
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
    // runtime 的打印观察者按输出模式直接写 stdout；流式调用方自己消费事件，裸文本会
    // 插进它的输出（CLI --stream 的 JSONL 就是这样被污染的），所以本轮内部按 Quiet 装配。
    let mut stream_config = config.clone();
    stream_config.mode = OutputMode::Quiet;
    // 每轮一条独立总线：本轮派生的子 agent 把实时进度广播进来，下面的 pump 再把
    // 它转成 turn 事件。日志里只保留最终的 task.state 效果，这里的进度一律不落盘。
    let (bus, progress_events) =
        tokio::sync::broadcast::channel::<drust_runtime::drust_team::AgentProgress>(128);
    // 观察者必须在装配前交给 runtime（agent 与遥测都由插件装配），但 session_id
    // 要到 runtime 打开会话之后才知道，所以先用延迟绑定的事件流。
    let stream = Arc::new(StreamHooks::deferred(tx.clone()));
    let observer: Arc<dyn RunHooks> = stream.clone();
    let mut runtime =
        build_runtime_with_bus(&stream_config, session, Some(observer), Some(bus)).await?;
    let mut writer = runtime.take_session_writer().map_err(runtime_error)?;
    stream.set_session_id(writer.session_id().as_str());
    let progress_tx = tx.clone();
    let progress_pump = tokio::spawn(pump_subagent_progress(progress_events, progress_tx));
    let agent = runtime.agent.0.clone();
    cancel.bind(agent.cancel_handle());
    let mut watch = workspace_watch(&runtime, &writer);
    let first = agent.run(&mut writer, prompt).await;
    let result = match first {
        Ok(result) => {
            record_workspace(&mut watch, &mut writer)?;
            drive_goal(
                &stream_config,
                &runtime,
                agent.as_ref(),
                &mut writer,
                &mut watch,
                result,
            )
            .await
        }
        Err(err) => Err(err.into()),
    };
    // turn 已结束，但子 agent 可能活得更久；留着 pump 只会往没人读的 channel 里
    // 继续灌事件，所以收尾前直接 abort。
    progress_pump.abort();
    // abort 之后还要等它真正结束：pump 自己持有一个 tx 克隆，只要它还活着，
    // 调用方的接收端就看不到 channel 关闭，会一直等下去、收不到最后的 turn 事件。
    let _ = progress_pump.await;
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

/// 把子 agent 的实时进度转成 turn 事件，直到总线关闭。
///
/// 滞后（`Lagged`）只说明观察者丢了若干条进度，本轮本身没有失败，所以补发一条
/// [`TurnEvent::SubagentProgressLagged`] 而不是 Error：前端应提示「进度显示可能
/// 不完整」，绝不能据此判本轮失败。
async fn pump_subagent_progress(
    mut progress_events: tokio::sync::broadcast::Receiver<drust_runtime::drust_team::AgentProgress>,
    progress_tx: UnboundedSender<TurnEvent>,
) {
    loop {
        match progress_events.recv().await {
            Ok(progress) => {
                let _ = progress_tx.send(TurnEvent::from_agent_progress(&progress));
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                let _ = progress_tx.send(TurnEvent::SubagentProgressLagged { missed });
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// 与 [`run_scheduled_turn`] 相同，但把这一轮暴露给调用方的取消令牌。
///
/// 定时任务跑在后台，用户可能随时关掉或改动计划，调用方需要一个能中止正在跑的
/// 这一轮的把手；取消只影响这一轮，日志与其他流程与普通定时 turn 完全一致。
pub async fn run_scheduled_turn_with_cancel(
    config: &HeadlessConfig,
    prompt: &str,
    schedule: &str,
    scheduled_for: i64,
    missed: u32,
    cancel: CancelToken,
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
    let agent = runtime.agent.0.clone();
    // 取消句柄必须在 run 之前绑定，否则启动瞬间的取消会落空。
    cancel.bind(agent.cancel_handle());
    let mut watch = workspace_watch(&runtime, &writer);
    let result = agent.run(&mut writer, prompt).await?;
    record_workspace(&mut watch, &mut writer)?;
    let result = drive_goal(
        config,
        &runtime,
        agent.as_ref(),
        &mut writer,
        &mut watch,
        result,
    )
    .await?;
    Ok(outcome(&writer, result))
}

/// 跑一次由定时任务触发的 turn。
///
/// 会话是全新的，header 里写 `origin = schedule`；header（含 model.selected）由存储层
/// 写入，紧接着才是 `schedule.fired`，让后来的读者知道这条 prompt 不是用户敲的。其余流程
/// 与普通 turn 完全一致，包括 workspace diff。
pub async fn run_scheduled_turn(
    config: &HeadlessConfig,
    prompt: &str,
    schedule: &str,
    scheduled_for: i64,
    missed: u32,
) -> Result<TurnOutcome> {
    run_scheduled_turn_with_cancel(
        config,
        prompt,
        schedule,
        scheduled_for,
        missed,
        CancelToken::new(),
    )
    .await
}

/// 为本轮从 `runtime.workspace` 服务取 watcher。
///
/// 根目录取会话 header 的 cwd；`runtime-workspace` 行被删掉（或服务被关闭）时
/// 返回 None/disabled，本轮就不记录 workspace 事件，不会报错。
fn workspace_watch(
    runtime: &drust_runtime::Runtime,
    writer: &drust_runtime::drust_session::SessionWriter,
) -> Option<WorkspaceWatch> {
    runtime
        .workspace
        .as_ref()
        .map(|workspace| workspace.watch_for(writer))
}

/// 记一次本轮工作区快照；没有 workspace 服务时什么都不做。
fn record_workspace(watch: &mut Option<WorkspaceWatch>, writer: &mut SessionWriter) -> Result<()> {
    if let Some(watch) = watch.as_mut() {
        watch.record(writer)?;
    }
    Ok(())
}

// 失败/中止轮次的工作区改动尽力记录；写日志失败不能盖住原来的 turn 错误。
fn record_workspace_best_effort(watch: &mut Option<WorkspaceWatch>, writer: &mut SessionWriter) {
    if let Some(watch) = watch.as_mut() {
        let _ = watch.record(writer);
    }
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
    let agent = runtime.agent.0.clone();
    let mut watch = workspace_watch(&runtime, &writer);
    let result = agent.resume(&mut writer).await;
    if result.is_err() {
        record_workspace_best_effort(&mut watch, &mut writer);
    }
    let result = result?;
    record_workspace(&mut watch, &mut writer)?;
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

/// 目标驱动：模型用 `goal` 工具设定目标后，自动继续若干轮。
///
/// 每轮都是一次真实 turn（日志里有 run.started 与 user.message），提示词说明
/// 这是自动继续，避免把合成提示误当成用户的新指令。
async fn drive_goal(
    config: &HeadlessConfig,
    runtime: &drust_runtime::Runtime,
    agent: &dyn Agent,
    writer: &mut SessionWriter,
    watch: &mut Option<WorkspaceWatch>,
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
        record_workspace(watch, writer)?;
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

#[cfg(test)]
mod tests {
    // 只测子 agent 进度泵：滞后必须作为独立事件上报，不能伪装成本轮失败。
    use super::*;
    use drust_runtime::drust_team::AgentProgress;

    /// 缓冲小于发送量时，泵先收到 Lagged(n)，随后把剩下的进度照常转成事件；
    /// 全程不产生 Error。
    #[tokio::test]
    async fn lagged_progress_is_reported_as_lagged_not_as_an_error() {
        let (bus, events) = tokio::sync::broadcast::channel::<AgentProgress>(2);
        for index in 0..4 {
            bus.send(AgentProgress::TextDelta {
                agent: "agent-1".to_string(),
                delta: format!("chunk-{index}"),
            })
            .expect("send progress");
        }
        // 关掉发送端，泵读到 Closed 后自行结束。
        drop(bus);
        let (turn_tx, mut turn_rx) = tokio::sync::mpsc::unbounded_channel();
        let pump = tokio::spawn(pump_subagent_progress(events, turn_tx));
        let mut turn_events = Vec::new();
        while let Some(event) = turn_rx.recv().await {
            turn_events.push(event);
        }
        pump.await.expect("pump joins");

        assert!(
            matches!(
                turn_events.first(),
                Some(TurnEvent::SubagentProgressLagged { missed: 2 })
            ),
            "lagged first: {turn_events:?}"
        );
        assert_eq!(
            turn_events.len(),
            3,
            "one lagged plus two kept: {turn_events:?}"
        );
        assert!(
            turn_events.iter().skip(1).all(|event| matches!(
                event,
                TurnEvent::SubagentProgress { agent, .. } if agent == "agent-1"
            )),
            "kept progress keeps flowing: {turn_events:?}"
        );
        assert!(
            !turn_events
                .iter()
                .any(|event| matches!(event, TurnEvent::Error { .. })),
            "lagging is not a failure: {turn_events:?}"
        );
    }
}
