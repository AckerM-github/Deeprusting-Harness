//! 循环本体。
//!
//! 一个 turn 是：一条用户消息，然后不断走 step，直到模型不再要求工具。每个
//! step 是一次模型调用；如果模型要工具，再加一批工具调用。每个落地事件都在
//! 下一次决策前追加进日志，所以崩溃后留下的前缀总是可重放、可续跑的。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use sha2::{Digest, Sha256};

use drust_core::{
    now_ms, CallId, Message, MessageId, MessageSource, Part, Role, RunId, StepId, TraceId, TurnId,
};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall};
use drust_session::event::{
    CompactionDoneData, DeliverablePresentedData, GoalChangedData, GoalData, PlanModeData,
    TaskHandoffData, TaskHandoffResultData, TaskStateData, TitleData, TodoWrittenData,
};
use drust_session::{
    fold, read_session, AbortBy, ApprovalDecidedData, ApprovalOutcome, ApprovalRecord,
    ApprovalRequestedData, AssistantMessageData, Budgets, Empty, Event, EventIds, EventKind,
    FinishReason, GoalState, HookDeniedData, InterceptorAppliedData, InterceptorDeniedData,
    MessageData, QuestionAnsweredBy, QuestionAnsweredData, QuestionRequestedData,
    RunCheckpointData, RunFinishedData, RunStartedData, RunStatus, SessionHeader, SessionView,
    SessionWriter, ToolCallData, ToolCallRecord, ToolCallStatus, ToolResultData, TurnEndedData,
    TurnReason,
};
use drust_tools::{Registry, ToolContext, ToolEffect, ToolOutcome};

use crate::approval::{approval_id_for, ApprovalPolicy, ApprovalRequest};
use crate::budget::{BudgetLimits, BudgetStop, BudgetUsage};
use crate::compact::{self, CompactionPolicy};
use crate::context::{self, ContextPlan};
use crate::error::{AgentError, Result};
use crate::events::{Denial, EventBus, ToolCallEvent};
use crate::executor::{NativeExecutor, ToolExecutor, ToolRun};
use crate::hooks::{notify, NoopHooks, RunHooks};
use crate::idempotency::idempotency_key;
use crate::interceptor::{AppliedChange, InterceptorChain, InterceptorDenial, InterceptorRegistry};
use crate::question::{QuestionAnswer, QuestionAsker, QuestionRequest};
use crate::title::{normalize_title, TitlePolicy};

/// 一次 run 的产物。
#[derive(Debug, Clone)]
pub struct RunResult {
    /// run id，这次 run 的每个事件也都带着它。
    pub run_id: RunId,
    /// 终态。
    pub status: RunStatus,
    /// turn 为什么停下。
    pub reason: TurnReason,
    /// 这个 turn 最后一段 assistant 文本。
    pub final_text: String,
    /// 发起的模型调用次数。
    pub steps: u32,
    /// 执行的工具调用数。
    pub tool_calls: u32,
    /// 用量记账。
    pub usage: BudgetUsage,
    /// 最后一条已落盘的消息。
    pub last_message_id: Option<MessageId>,
}

/// 运行中的 provider 流多久重新检查一次取消标志。
///
/// 流式等待的是 provider，模型卡住时没有事件可响应；靠轮询把「被打断的 turn
/// 还能说多久」限制在一个确定的上限内。
const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// 驱动一个会话，一次跑一个 turn。
pub struct AgentLoop {
    provider: Arc<dyn LlmProvider>,
    model: String,
    tools: Registry,
    system: Option<String>,
    limits: BudgetLimits,
    hooks: Arc<dyn RunHooks>,
    /// 审批之后、执行之前询问的策略钩子。
    event_bus: Arc<EventBus>,
    approval: ApprovalPolicy,
    temperature: Option<f32>,
    max_tokens_per_call: Option<u32>,
    compaction: CompactionPolicy,
    /// 模型调用前如何缩短过长的工具结果。
    prune: compact::PrunePolicy,
    auto_title: Option<TitlePolicy>,
    cancel: Arc<AtomicBool>,
    /// 这个循环如何执行工具调用；`None` 表示用内置执行器。
    executor: Option<Arc<dyn ToolExecutor>>,
    /// 交给每次工具调用的 OS 级隔离。
    sandbox: Option<Arc<dyn drust_sandbox::Sandbox>>,
    /// 易变的每 turn 环境，只随最新用户消息发送。
    turn_context: Option<String>,
    /// 谁能回答 `ask_user_question`；`None` 表示没人能回答。
    question_asker: Option<Arc<dyn QuestionAsker>>,
    /// 每个新 turn 是否从 plan 模式开始（只读，直到 `exit_plan_mode`）。
    plan_mode: bool,
    /// 循环内拦截链的注册表；每轮 run 开头快照成不可变链。
    interceptors: Arc<InterceptorRegistry>,
}

impl AgentLoop {
    /// 围绕 provider、模型 id 与工具注册表构建循环。
    pub fn new(provider: Arc<dyn LlmProvider>, model: impl Into<String>, tools: Registry) -> Self {
        Self {
            provider,
            model: model.into(),
            tools,
            system: None,
            limits: BudgetLimits::default(),
            hooks: Arc::new(NoopHooks),
            event_bus: Arc::new(EventBus::new()),
            approval: ApprovalPolicy::default(),
            temperature: None,
            max_tokens_per_call: None,
            compaction: CompactionPolicy::default(),
            prune: compact::PrunePolicy::default(),
            auto_title: None,
            cancel: Arc::new(AtomicBool::new(false)),
            executor: None,
            sandbox: None,
            turn_context: None,
            question_asker: None,
            plan_mode: false,
            interceptors: Arc::new(InterceptorRegistry::new()),
        }
    }

    /// 设置随每次请求发送的系统提示。
    pub fn with_system(mut self, system: Option<String>) -> Self {
        self.system = system;
        self
    }

    /// 设置预算上限。
    pub fn with_limits(mut self, limits: BudgetLimits) -> Self {
        self.limits = limits;
        self
    }

    /// 设置观察者。
    pub fn with_hooks(mut self, hooks: Arc<dyn RunHooks>) -> Self {
        self.hooks = hooks;
        self
    }

    /// 设置每次工具调用在审批之后、执行之前询问的策略总线。
    ///
    /// handler 可以否决调用；否决绝不执行工具，并记为一条失败的 `tool.result`
    /// 加一条 `hook.denied` 事件。
    pub fn with_event_bus(mut self, bus: Arc<EventBus>) -> Self {
        self.event_bus = bus;
        self
    }

    /// 替换这个循环执行一个 step 工具调用的方式。
    pub fn with_executor(mut self, executor: Arc<dyn ToolExecutor>) -> Self {
        self.executor = Some(executor);
        self
    }

    /// 这个循环用的执行器：注入的那个，否则内置默认实现。
    ///
    /// 默认执行器按需构建，这样无论 builder 的调用顺序如何，它都能看到循环最终
    /// 持有的 hooks。
    fn resolve_executor(&self) -> Arc<dyn ToolExecutor> {
        match &self.executor {
            Some(executor) => Arc::clone(executor),
            None => Arc::new(
                NativeExecutor::new(self.tools.clone()).with_hooks(Arc::clone(&self.hooks)),
            ),
        }
    }

    /// 把每次工具调用限制在 OS 级沙箱里。
    pub fn with_sandbox(mut self, sandbox: Arc<dyn drust_sandbox::Sandbox>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// 每次调用的上下文：工作目录、取消标志与沙箱。
    fn tool_context(&self, cwd: &str) -> ToolContext {
        let ctx = ToolContext::with_cancel_flag(cwd, Arc::clone(&self.cancel));
        match &self.sandbox {
            Some(sandbox) => ctx.with_sandbox(Arc::clone(sandbox)),
            None => ctx,
        }
    }

    /// 设置工具请求审批时怎么做。
    pub fn with_approval(mut self, policy: ApprovalPolicy) -> Self {
        self.approval = policy;
        self
    }

    /// 设置采样温度。
    pub fn with_temperature(mut self, temperature: Option<f32>) -> Self {
        self.temperature = temperature;
        self
    }

    /// 限制每次模型调用的 completion token 数。
    pub fn with_max_tokens_per_call(mut self, max_tokens: Option<u32>) -> Self {
        self.max_tokens_per_call = max_tokens;
        self
    }

    /// 设置这个循环何时压缩、保留多少。
    pub fn with_compaction(mut self, policy: CompactionPolicy) -> Self {
        self.compaction = policy;
        self
    }

    /// 设置模型调用前如何缩短过长的工具结果。
    ///
    /// 裁剪只改请求：日志保留全文，模型看到的是一条已放不下的结果的头部与
    /// 尾部。
    pub fn with_prune_policy(mut self, policy: compact::PrunePolicy) -> Self {
        self.prune = policy;
        self
    }

    /// 新会话的第一次 run 结束后自动命名。
    ///
    /// 起标题会给那次 run 多花一次模型调用，并在 `run.finished` 之后落成一条
    /// `session.title` 事件。它绝不改变 run 的结果：调用失败或不可用就跳过。
    pub fn with_auto_title(mut self, policy: TitlePolicy) -> Self {
        self.auto_title = Some(policy);
        self
    }

    /// 别的任务可以翻转它来停止这次 run 的句柄。
    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// 把易变环境（cwd、本地时间）挂到下一次 run 上。
    ///
    /// 文本随每个 step 的最新用户消息发送、从不写进日志，所以 system prompt 可
    /// 以保持可缓存。
    pub fn with_turn_context(mut self, context: impl Into<String>) -> Self {
        self.turn_context = Some(context.into());
        self
    }

    /// 设置谁来回答经 `ask_user_question` 提出的问题。
    ///
    /// 没有 asker 时每个问题都 fail-closed，错误码 `question_unavailable`。
    pub fn with_question_asker(mut self, asker: Arc<dyn QuestionAsker>) -> Self {
        self.question_asker = Some(asker);
        self
    }

    /// 让每个新 turn 从 plan 模式开始：允许读，不允许改。
    ///
    /// 这个开关在第一个 step 之前记为 `plan.mode` 事件，所以崩溃或续跑看到的是
    /// 模型看到的同一个模式。当某个工具记录 `plan.mode = execute`（`exit_plan_mode`
    /// 工具）时循环离开 plan 模式；这个开关打开时，下一个 turn 又会从 plan 模式
    /// 开始。
    pub fn with_plan_mode(mut self, plan_mode: bool) -> Self {
        self.plan_mode = plan_mode;
        self
    }

    /// 设置循环内拦截链的注册表。
    ///
    /// 每轮 run 开始时对注册表做一次不可变快照：回合中途的增删不生效，下一轮
    /// 才看得到。快照无效（重名、未知依赖或依赖环）时该轮在写任何事件之前直接
    /// 返回 [`AgentError::Interceptor`]。
    pub fn with_interceptors(mut self, interceptors: Arc<InterceptorRegistry>) -> Self {
        self.interceptors = interceptors;
        self
    }

    /// 把拦截器注册表快照成这一轮使用的不可变链。
    fn snapshot_interceptors(&self) -> Result<InterceptorChain> {
        Ok(self.interceptors.snapshot()?)
    }

    /// 请求 run 在下一个安全边界停下。
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// 在 writer 背后的会话上跑一个 turn。
    ///
    /// # Errors
    ///
    /// prompt 只有空白时返回 [`AgentError::EmptyPrompt`]；日志读写或 provider
    /// 失败按 [`AgentError`] 的对应变体返回；拦截链快照无效时返回
    /// [`AgentError::Interceptor`]，且不写任何事件。
    pub async fn run(&self, writer: &mut SessionWriter, prompt: &str) -> Result<RunResult> {
        if prompt.trim().is_empty() {
            return Err(AgentError::EmptyPrompt);
        }
        let chain = self.snapshot_interceptors()?;
        let started = Instant::now();
        let (header, events) = self.load(writer)?;
        let mut state = TurnState::new(RunId::new(), TurnId::new(), TraceId::new(), events);

        notify(|| self.hooks.run_started(&state.run_id));
        state.events.push(writer.append(
            state.run_ids(),
            EventKind::RunStarted(RunStartedData {
                provider: self.provider.name().to_string(),
                model: self.model.clone(),
            }),
        )?);
        state
            .events
            .push(writer.append(state.turn_ids(), EventKind::TurnStarted(Empty {}))?);

        let user_message = Message::user(prompt, now_ms(), MessageSource::User);
        state.last_message_id = Some(user_message.id.clone());
        let step_id = StepId::new();
        state.events.push(writer.append(
            state.step_ids(&step_id),
            EventKind::UserMessage(MessageData {
                message: user_message,
            }),
        )?);

        // plan 模式在第一个 step 之前记录，好让模型与续跑的 run 看到同一个
        // 开关。已在 plan 模式的会话不会重复切换：模式是状态，不是每 turn 的
        // 计数器。
        if self.plan_mode {
            let previous = fold(&header, &state.events);
            if previous.state.plan_mode.as_deref() != Some("plan") {
                state.events.push(writer.append(
                    EventIds::default(),
                    EventKind::PlanMode(PlanModeData {
                        mode: "plan".to_string(),
                    }),
                )?);
            }
        }

        self.drive(writer, &header, state, started, true, &chain)
            .await
    }

    /// 续跑日志认为仍未结束的 run，不需要新的 prompt。
    ///
    /// 什么都不重写：新事件只是接着未完成 run 的序列往后写。checkpoint 仍列为
    /// 在飞的调用会先被收尾——结果没落地的按记录里的幂等键重跑，已落地的跳过
    /// ——所以续跑绝不会重复日志已记录的副作用。checkpoint 完全不知道的调用
    /// 保持无回答，fold 会把它们变成模型可读的修复消息。
    ///
    /// # Errors
    ///
    /// 日志里没有未完成 run 时返回 [`AgentError::NothingToResume`]；其余错误
    /// 同 [`AgentLoop::run`]，包括拦截链快照无效时返回 [`AgentError::Interceptor`]。
    pub async fn resume(&self, writer: &mut SessionWriter) -> Result<RunResult> {
        let started = Instant::now();
        let (header, events) = self.load(writer)?;
        let open = open_run(&events).ok_or(AgentError::NothingToResume)?;
        let chain = self.snapshot_interceptors()?;
        let mut state = TurnState::resume(open, &header, events);
        notify(|| self.hooks.run_started(&state.run_id));
        self.recover_orphaned_calls(writer, &header, &mut state, &chain)
            .await?;
        self.drive(writer, &header, state, started, false, &chain)
            .await
    }

    /// 读取 header 与磁盘上已有的全部事件。
    fn load(&self, writer: &SessionWriter) -> Result<(SessionHeader, Vec<Event>)> {
        let header = writer.header().clone();
        let session_id = writer.session_id().clone();
        let dir = writer
            .path()
            .parent()
            .unwrap_or(Path::new("."))
            .to_path_buf();
        let events = read_session(&dir, session_id)?.events;
        Ok((header, events))
    }

    /// 收尾上次 checkpoint 里仍列为在飞的调用。
    ///
    /// 判断「哪些调用还开着」的权威是 checkpoint，而不是原始的 `tool.call`
    /// 流：一条 `pending` 或 `running` 记录如果找不到对应的 `tool.result`，它的
    /// 副作用可能落地了也可能没有。重跑时使用 checkpoint 携带的幂等键，遵守
    /// 该键的宿主在崩溃前后最多只执行它一次。日志已经回答过的调用——或崩溃前
    /// 就已结束的记录——绝不再碰：记录下来的结果就是最终结果。
    ///
    /// 仍需要审批的调用，只有策略允许、或日志已记录过 `allowed` 决定时才重跑；
    /// 否则保持无回答，由 fold 交给模型一条修复消息——这比悄悄绕过审批门更
    /// 安全。
    async fn recover_orphaned_calls(
        &self,
        writer: &mut SessionWriter,
        header: &SessionHeader,
        state: &mut TurnState,
        chain: &InterceptorChain,
    ) -> Result<()> {
        // 恢复的调用在崩溃前已经写下了 `tool.call`：参数早已定稿，所以这里不
        // 再过 `tool_pre`（它只允许在写 `tool.call` 之前运行）；执行之后仍照常
        // 过 `tool_post`，再写 `tool.result`。
        let recovery_step = state.steps.saturating_sub(1);
        // 日志已回答的每个调用及其结局。checkpoint 可能落后于日志（进程死在
        // `tool.result` 与关闭该调用的 checkpoint 之间），所以这里把已回答的
        // 记录校正过来，绝不再执行。
        let mut answered: HashMap<CallId, ToolCallStatus> = HashMap::new();
        for event in &state.events {
            if let EventKind::ToolResult(data) = &event.kind {
                let status = if data.message.is_error {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                };
                answered.insert(data.call_id.clone(), status);
            }
        }
        for record in &mut state.records {
            if matches!(
                record.state,
                ToolCallStatus::Pending | ToolCallStatus::Running
            ) {
                if let Some(status) = answered.get(&record.call_id) {
                    record.state = *status;
                }
            }
        }
        // 在幂等键出现之前写下的 checkpoint 里，记录可能没有键。补上该调用本应
        // 有的键，让重试——以及之后每一次续跑——都能按与全新调用相同的条件去重，
        // 已完成的记录也保留这个键。
        let session_id = writer.session_id().as_str().to_string();
        for record in &mut state.records {
            if record.idempotency_key.is_some() {
                continue;
            }
            let Some(arguments) = state.events.iter().find_map(|event| match &event.kind {
                EventKind::ToolCall(data) if data.call_id == record.call_id => {
                    Some(data.arguments.as_str())
                }
                _ => None,
            }) else {
                continue;
            };
            record.idempotency_key = Some(idempotency_key(
                &session_id,
                record.call_id.as_str(),
                arguments,
            ));
        }
        // 记录下标、原 `tool.call` 使用的事件信封（这样结果落在同一个 step），
        // 以及调用本身。
        let mut recover: Vec<(usize, EventIds, CallId, ToolCall)> = Vec::new();
        for (index, record) in state.records.iter().enumerate() {
            if answered.contains_key(&record.call_id)
                || !matches!(
                    record.state,
                    ToolCallStatus::Pending | ToolCallStatus::Running
                )
            {
                continue;
            }
            let Some(event) = state.events.iter().find(|event| {
                matches!(&event.kind, EventKind::ToolCall(data) if data.call_id == record.call_id)
            }) else {
                continue;
            };
            let EventKind::ToolCall(data) = &event.kind else {
                continue;
            };
            let parsed: Value = serde_json::from_str(&data.arguments).unwrap_or(Value::Null);
            if self.tools.requires_approval(&record.name, &parsed)
                && !self.call_may_run_on_resume(&record.call_id, state)
            {
                continue;
            }
            recover.push((
                index,
                event.ids.clone(),
                record.call_id.clone(),
                ToolCall {
                    id: record.call_id.as_str().to_string(),
                    name: record.name.clone(),
                    arguments: data.arguments.clone(),
                },
            ));
        }
        // 总线对恢复的调用与全新调用按同一条件审查。已经落地的否决有结果，不会
        // 在这里被收集，只有「宣告之后、否决之前」崩溃才会走到这个检查；此时
        // 调用被回答，而不是被执行。
        let mut runnable: Vec<(usize, EventIds, CallId, ToolCall)> = Vec::new();
        for entry in recover {
            let (index, ref ids, ref call_id, ref call) = entry;
            let event = ToolCallEvent {
                tool: call.name.as_str(),
                call_id,
                arguments: call.arguments.as_str(),
                session: writer.session_id(),
            };
            match self.event_bus.veto(&event) {
                None => runnable.push(entry),
                Some(denial) => {
                    let run = hook_denial_run(&denial.reason);
                    let ToolRun {
                        outcome,
                        error_code,
                        ..
                    } = run;
                    let message = Message::tool_result(
                        call_id.as_str(),
                        outcome.content.clone(),
                        outcome.is_error,
                        now_ms(),
                    );
                    state.last_message_id = Some(message.id.clone());
                    state.events.push(writer.append(
                        ids.clone(),
                        EventKind::ToolResult(ToolResultData {
                            call_id: call_id.clone(),
                            message,
                            error_code,
                        }),
                    )?);
                    state.events.push(writer.append(
                        ids.clone(),
                        EventKind::HookDenied(HookDeniedData {
                            hook: denial.hook.clone(),
                            call: call_id.clone(),
                            tool: call.name.clone(),
                            reason: denial.reason.clone(),
                        }),
                    )?);
                    if let Some(record) = state.records.get_mut(index) {
                        record.state = ToolCallStatus::Failed;
                    }
                    state.usage.tool_calls += 1;
                }
            }
        }
        if runnable.is_empty() {
            return Ok(());
        }

        let view = fold(header, &state.events);
        let cwd = view.state.cwd.clone().unwrap_or_else(|| header.cwd.clone());
        let calls: Vec<(CallId, ToolCall)> = runnable
            .iter()
            .map(|(_, _, call_id, call)| (call_id.clone(), call.clone()))
            .collect();
        let executor = self.resolve_executor();
        let ctx = self.tool_context(cwd.as_str());
        let executed = executor.execute(&calls, &ctx, &self.cancel).await;
        for ((index, ids, call_id, call), run) in runnable.iter().zip(executed) {
            let Some(run) = run else {
                // 在它开跑前就被取消了；保持未完成，留给之后的续跑。
                continue;
            };
            let run = apply_tool_post(
                chain,
                writer,
                state,
                ToolPostScope {
                    step: recovery_step,
                    ids: ids.clone(),
                    call_id,
                    call,
                },
                run,
            )?;
            let ToolRun {
                outcome,
                error_code,
                ..
            } = run;
            let message = Message::tool_result(
                call_id.as_str(),
                outcome.content.clone(),
                outcome.is_error,
                now_ms(),
            );
            state.last_message_id = Some(message.id.clone());
            state.events.push(writer.append(
                ids.clone(),
                EventKind::ToolResult(ToolResultData {
                    call_id: call_id.clone(),
                    message,
                    error_code,
                }),
            )?);
            for effect in &outcome.effects {
                match effect_event(effect) {
                    Some(kind) => {
                        state.events.push(writer.append(EventIds::default(), kind)?);
                    }
                    None => {
                        tracing::warn!(
                            kind = %effect.kind,
                            "a tool asked for an effect the loop does not record"
                        );
                    }
                }
            }
            if let Some(record) = state.records.get_mut(*index) {
                record.state = if outcome.is_error {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                };
            }
            state.usage.tool_calls += 1;
        }
        Ok(())
    }

    /// 续跑时，一个仍需审批的调用能否再次执行。
    fn call_may_run_on_resume(&self, call_id: &CallId, state: &TurnState) -> bool {
        match &self.approval {
            ApprovalPolicy::Allow => true,
            ApprovalPolicy::Deny => false,
            ApprovalPolicy::Ask { .. } => {
                let approval_id = approval_id_for(call_id);
                state.events.iter().any(|event| {
                    matches!(&event.kind, EventKind::ApprovalDecided(data)
                        if data.approval_id == approval_id
                            && data.outcome == ApprovalOutcome::Allowed)
                })
            }
        }
    }

    /// 驱动 step 直到 turn 停下，每个事件一落地就写进日志。
    async fn drive(
        &self,
        writer: &mut SessionWriter,
        header: &SessionHeader,
        mut state: TurnState,
        started: Instant,
        is_new_run: bool,
        chain: &InterceptorChain,
    ) -> Result<RunResult> {
        let run_ids = state.run_ids();
        let turn_ids = state.turn_ids();
        let session_id = writer.session_id().as_str().to_string();
        let mut step_id = StepId::new();
        // 每次 run 只尝试一次压缩：总是返回不可用文本的模型，不能让每个 step
        // 都白花一次摘要调用。
        let mut compaction_suspended = false;

        let (status, reason) = loop {
            state.usage.wall_ms = started.elapsed().as_millis() as u64;
            if self.cancel.load(Ordering::SeqCst) {
                break (
                    RunStatus::Cancelled,
                    TurnReason::Aborted {
                        by: AbortBy::User,
                        message: None,
                    },
                );
            }
            if let Some(stop) = self.limits.exhausted(&state.usage, state.steps) {
                break (
                    RunStatus::Failed,
                    budget_reason(stop, &self.limits, state.steps),
                );
            }

            // 一个 step：checkpoint、模型调用、assistant 消息、工具。
            state
                .events
                .push(writer.append(state.step_ids(&step_id), EventKind::StepStarted(Empty {}))?);
            notify(|| self.hooks.step_started(state.steps));
            let mut view = fold(header, &state.events);
            // plan 模式只读：在某个工具记录 `plan.mode = execute` 之前，下面的
            // 门禁会拒绝改状态的调用。每个 step 都重读折叠状态，所以本次 run
            // 内的退出在下一个 step 就生效，而不是等到下一个 turn。
            let plan_read_only = view.state.plan_mode.as_deref() == Some("plan");
            let last_seq = writer.last_seq();
            state.events.push(writer.append(
                run_ids.clone(),
                EventKind::RunCheckpoint(checkpoint(
                    last_seq,
                    RunStatus::Running,
                    &state.usage,
                    state.records.clone(),
                    state.approvals.clone(),
                    view.last_message_id.clone(),
                )),
            )?);

            let mut plan = context::plan(
                &view,
                &self.tools,
                self.system.as_deref(),
                self.turn_context.as_deref(),
            );
            // 请求一旦过大，就用摘要替换掉最旧的一截对话，并从日志重建计划。
            if !compaction_suspended && plan.estimated_tokens > self.compaction.threshold_tokens {
                // 先做便宜的：缩短模型已经读过的工具结果。日志保留全文，不丢信息
                // 也不花模型调用；只有请求仍然过大时才跑摘要压缩。
                let pruned = compact::prune_tool_results(&mut plan.messages, &self.prune);
                if pruned > 0 {
                    plan.estimated_tokens = context::estimate_tokens(
                        &plan.messages,
                        &self.tools.specs(),
                        self.system.as_deref(),
                    );
                }
            }
            if !compaction_suspended
                && plan.estimated_tokens > self.compaction.threshold_tokens
                && compact::select_range_by_budget(&plan.messages, &self.compaction).is_some()
            {
                let ids = state.step_ids(&step_id);
                match self.compact(writer, &mut state, &view, ids).await {
                    Ok(Some(_)) => {
                        view = fold(header, &state.events);
                        plan = context::plan(
                            &view,
                            &self.tools,
                            self.system.as_deref(),
                            self.turn_context.as_deref(),
                        );
                    }
                    Ok(None) => compaction_suspended = true,
                    Err(err) => break failure(err),
                }
            }
            // pre_step：在最终请求发出前拿当前消息上下文（已应用压缩与工具结果
            // 裁剪，并带本轮运行时环境），允许注入或裁剪消息。压缩的选择只依据
            // 日志折叠出的历史，所以改写放在压缩之后，避免被压缩后的重建计划
            // 丢掉；改写只影响本次请求，不写日志。
            let pre_step = chain.pre_step(state.steps, plan.messages.clone());
            let ids = state.step_ids(&step_id);
            audit_interception(
                writer,
                &mut state,
                ids,
                &pre_step.applied,
                pre_step.denied.as_ref(),
                None,
            )?;
            if let Some(denial) = pre_step.denied.as_ref() {
                break interceptor_blocked(denial);
            }
            plan.messages = pre_step.value;
            plan.estimated_tokens = context::estimate_request_tokens(
                &plan.messages,
                &plan.tools,
                plan.system.as_deref(),
            );
            // before_request：最终请求发出前可以改 system、tools 与请求参数，
            // 也可以拒绝；改写同样只影响本次请求。
            let request = self.request(&plan);
            let intercepted = chain.before_request(state.steps, request);
            let ids = state.step_ids(&step_id);
            audit_interception(
                writer,
                &mut state,
                ids,
                &intercepted.applied,
                intercepted.denied.as_ref(),
                None,
            )?;
            if let Some(denial) = intercepted.denied.as_ref() {
                break interceptor_blocked(denial);
            }
            let request = intercepted.value;
            // hooks 与 token 估算看到的是拦截后真正发出的请求。
            plan.messages = request.messages.clone();
            plan.system = request.system.clone();
            plan.tools = request.tools.clone();
            plan.estimated_tokens = context::estimate_request_tokens(
                &plan.messages,
                &plan.tools,
                plan.system.as_deref(),
            );
            // 拦截器可能换了模型；assistant 消息的来源要记真正被调用的那个。
            let request_model = request.model.clone();
            let call_started = Instant::now();
            let reply = match self.stream(request).await {
                Ok(reply) => reply,
                Err(err) => break failure(err),
            };
            let call_duration_ms = call_started.elapsed().as_millis() as u64;
            let step_number = state.steps + 1;
            notify(|| {
                self.hooks
                    .model_call_finished(step_number, call_duration_ms, &plan, &reply)
            });

            if let Some(reported) = reply.usage.as_ref() {
                state.usage.add_usage(reported);
            } else {
                state.usage.input_tokens += plan.estimated_tokens;
                state.usage.output_tokens += (reply.text.chars().count() as u64).div_ceil(4);
            }

            // tool_pre：在参数定稿（写 assistant 消息里的调用、`tool.call` 与
            // checkpoint）之前校验、规范化或改写每个调用。被拒绝的调用保留拒绝
            // 发生前的参数并照常宣告，但不审批、不进事件总线、不执行。
            let mut calls: Vec<(CallId, ToolCall)> = Vec::new();
            let mut pre_denied: Vec<Option<InterceptorDenial>> = Vec::new();
            let mut parts: Vec<Part> = Vec::new();
            if !reply.reasoning.is_empty() {
                parts.push(Part::Reasoning {
                    text: reply.reasoning.clone(),
                });
            }
            if !reply.text.is_empty() {
                parts.push(Part::Text {
                    text: reply.text.clone(),
                });
            }
            for call in &reply.tool_calls {
                let call_id = CallId::new();
                let mut final_call = call.clone();
                let mut denied = None;
                // 已中止的回复不会再宣告或执行任何调用，所以不拦截它们。
                if reply.finish_reason != FinishReason::Aborted {
                    let outcome = chain.tool_pre(
                        state.steps,
                        call_id.clone(),
                        &call.name,
                        call.arguments.clone(),
                    );
                    let ids = state.step_ids(&step_id);
                    audit_interception(
                        writer,
                        &mut state,
                        ids,
                        &outcome.applied,
                        outcome.denied.as_ref(),
                        Some((&call_id, call.name.as_str())),
                    )?;
                    // 定稿后的参数同时进入 assistant 消息、`tool.call`、审批、
                    // 幂等键与执行器，日志里不会出现两套调用参数。
                    final_call.arguments = outcome.value;
                    denied = outcome.denied;
                }
                parts.push(Part::ToolCall {
                    id: call_id.as_str().to_string(),
                    name: final_call.name.clone(),
                    arguments: final_call.arguments.clone(),
                });
                calls.push((call_id, final_call));
                pre_denied.push(denied);
            }

            if !parts.is_empty() {
                let message = Message::assistant(
                    parts,
                    now_ms(),
                    MessageSource::Model {
                        provider: self.provider.name().to_string(),
                        model: request_model.clone(),
                    },
                );
                if let Err(err) = message.validate() {
                    break (
                        RunStatus::Failed,
                        TurnReason::Error {
                            message: format!(
                                "provider produced an invalid assistant message: {err}"
                            ),
                            code: Some("provider_error".to_string()),
                        },
                    );
                }
                state.last_message_id = Some(message.id.clone());
                notify(|| self.hooks.assistant_message(&message));
                state.events.push(writer.append(
                    state.step_ids(&step_id),
                    EventKind::AssistantMessage(AssistantMessageData {
                        message,
                        finish_reason: reply.finish_reason,
                    }),
                )?);
            }
            state.final_text = reply.text.clone();

            if reply.finish_reason == FinishReason::Aborted {
                state
                    .events
                    .push(writer.append(state.step_ids(&step_id), EventKind::StepEnded(Empty {}))?);
                break (
                    RunStatus::Cancelled,
                    TurnReason::Aborted {
                        by: AbortBy::User,
                        message: None,
                    },
                );
            }

            if calls.is_empty() {
                state
                    .events
                    .push(writer.append(state.step_ids(&step_id), EventKind::StepEnded(Empty {}))?);
                state.steps += 1;
                break (RunStatus::Completed, TurnReason::Completed);
            }

            // 先宣告所有调用，再执行其中任何一个。
            for (call_id, call) in &calls {
                state.events.push(writer.append(
                    state.step_ids(&step_id),
                    EventKind::ToolCall(ToolCallData {
                        call_id: call_id.clone(),
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                    }),
                )?);
            }
            for (call_id, call) in &calls {
                state.records.push(ToolCallRecord {
                    call_id: call_id.clone(),
                    name: call.name.clone(),
                    state: ToolCallStatus::Pending,
                    // 键的生命周期长于调用：续跑发现结果已落地就忽略它，需要重跑
                    // 时则复用它，让宿主能对副作用去重。
                    idempotency_key: Some(idempotency_key(
                        &session_id,
                        call_id.as_str(),
                        &call.arguments,
                    )),
                });
            }
            let last_seq = writer.last_seq();
            state.events.push(writer.append(
                run_ids.clone(),
                EventKind::RunCheckpoint(checkpoint(
                    last_seq,
                    RunStatus::Running,
                    &state.usage,
                    state.records.clone(),
                    state.approvals.clone(),
                    state.last_message_id.clone(),
                )),
            )?);

            let cwd = view.state.cwd.clone().unwrap_or_else(|| header.cwd.clone());
            // 审批门禁。需要审批的调用按调用顺序逐个询问；不允许执行的调用也
            // 会拿到配对的工具结果，让 fold 看不到缺失的回答。
            let mut outcomes: Vec<Option<ToolRun>> = vec![None; calls.len()];
            let mut runnable: Vec<usize> = Vec::new();
            for (index, (call_id, call)) in calls.iter().enumerate() {
                // tool_pre 否决的调用到此为止：不审批、不进事件总线、不执行，
                // 只拿一条配对的失败结果。
                if let Some(denial) = pre_denied[index].as_ref() {
                    outcomes[index] = Some(interceptor_failure(denial));
                    continue;
                }
                // goal 工具自身没有副作用：goal 状态归循环所有，所以这里直接
                // 对照折叠出的 goal 回答这次调用，而不是交给工具执行。
                if call.name == "goal" {
                    let ids = state.step_ids(&step_id);
                    outcomes[index] = Some(resolve_goal(
                        writer,
                        &mut state,
                        ids,
                        &session_id,
                        call,
                        view.state.goal.as_ref(),
                    )?);
                    continue;
                }
                // 问题在审批门禁之前就被回答：向人提问不算副作用。等待就发生
                // 在这里、调用仍处于 pending 时，这样日志两半都会记录。
                if self.tools.asks_user(&call.name) {
                    let ids = state.step_ids(&step_id);
                    outcomes[index] = Some(
                        resolve_question(
                            writer,
                            &mut state,
                            ids,
                            self.question_asker.as_ref(),
                            call_id,
                            call,
                        )
                        .await?,
                    );
                    continue;
                }
                let parsed: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
                if plan_read_only && blocked_in_plan_mode(&call.name, &parsed) {
                    outcomes[index] = Some(plan_mode_failure(&call.name));
                    continue;
                }
                if !self.tools.requires_approval(&call.name, &parsed) {
                    runnable.push(index);
                    continue;
                }
                match &self.approval {
                    ApprovalPolicy::Allow => runnable.push(index),
                    ApprovalPolicy::Deny => {
                        outcomes[index] = Some(approval_failure(
                            "approval denied by policy",
                            "approval_rejected",
                        ));
                    }
                    ApprovalPolicy::Ask { approver, timeout } => {
                        let approver = approver.clone();
                        let timeout = *timeout;
                        let approval_id = approval_id_for(call_id);
                        state.events.push(writer.append(
                            state.step_ids(&step_id),
                            EventKind::ApprovalRequested(ApprovalRequestedData {
                                approval_id: approval_id.clone(),
                                tool_call_id: call_id.clone(),
                                tool_name: call.name.clone(),
                                reason: None,
                            }),
                        )?);
                        let request = ApprovalRequest {
                            approval_id: approval_id.clone(),
                            call_id: call_id.clone(),
                            tool: call.name.clone(),
                            arguments: call.arguments.clone(),
                            reason: None,
                        };
                        notify(|| self.hooks.approval_requested(&request));
                        let outcome = match timeout {
                            Some(limit) => {
                                match tokio::time::timeout(limit, approver.decide(&request)).await {
                                    Ok(outcome) => outcome,
                                    Err(_) => ApprovalOutcome::Unavailable,
                                }
                            }
                            None => approver.decide(&request).await,
                        };
                        state.events.push(writer.append(
                            state.step_ids(&step_id),
                            EventKind::ApprovalDecided(ApprovalDecidedData {
                                approval_id: approval_id.clone(),
                                outcome,
                            }),
                        )?);
                        state.approvals.push(ApprovalRecord {
                            approval_id,
                            outcome,
                        });
                        match outcome {
                            ApprovalOutcome::Allowed => runnable.push(index),
                            ApprovalOutcome::Rejected => {
                                outcomes[index] = Some(approval_failure(
                                    "approval rejected by the user",
                                    "approval_rejected",
                                ));
                            }
                            ApprovalOutcome::Cancelled => {
                                outcomes[index] = Some(approval_failure(
                                    "approval cancelled",
                                    "approval_cancelled",
                                ));
                            }
                            ApprovalOutcome::Unavailable => {
                                outcomes[index] = Some(approval_failure(
                                    "approval unavailable: no one answered",
                                    "approval_unavailable",
                                ));
                            }
                        }
                    }
                }
            }
            // 策略否决：每个通过审批门禁与 plan 模式检查的调用，在任何东西
            // 执行之前最后过一遍总线。否决对本次 step 是终局：调用绝不交给
            // 执行器，它的结果会在下面像其他失败调用一样配对。
            let mut denials: Vec<Option<Denial>> = vec![None; calls.len()];
            let mut allowed: Vec<usize> = Vec::with_capacity(runnable.len());
            for index in runnable {
                let (call_id, call) = &calls[index];
                let event = ToolCallEvent {
                    tool: call.name.as_str(),
                    call_id,
                    arguments: call.arguments.as_str(),
                    session: writer.session_id(),
                };
                match self.event_bus.veto(&event) {
                    Some(denial) => {
                        outcomes[index] = Some(hook_denial_run(&denial.reason));
                        denials[index] = Some(denial);
                    }
                    None => allowed.push(index),
                }
            }
            let runnable = allowed;
            let runnable_calls: Vec<(CallId, ToolCall)> =
                runnable.iter().map(|index| calls[*index].clone()).collect();
            let executor = self.resolve_executor();
            let ctx = self.tool_context(cwd.as_str());
            let executed = executor.execute(&runnable_calls, &ctx, &self.cancel).await;
            let mut executor_ran = vec![false; calls.len()];
            for (slot, index) in runnable.iter().enumerate() {
                outcomes[*index] = executed[slot].clone();
                executor_ran[*index] = executed[slot].is_some();
            }
            let mut any_failed = false;
            let mut aborted = false;
            for (index, (call_id, call)) in calls.iter().enumerate() {
                let run = match outcomes[index].clone() {
                    Some(entry) => entry,
                    None => {
                        aborted = true;
                        continue;
                    }
                };
                // tool_post：只在工具真的执行过之后、写 `tool.result` 前运行；
                // 审批/策略直接拒掉的调用没有工具输出，不经过它。被拒绝时工具
                // 已执行的 effects 仍保留。
                let run = if executor_ran[index] {
                    let step = state.steps;
                    let ids = state.step_ids(&step_id);
                    apply_tool_post(
                        chain,
                        writer,
                        &mut state,
                        ToolPostScope {
                            step,
                            ids,
                            call_id,
                            call,
                        },
                        run,
                    )?
                } else {
                    run
                };
                let ToolRun {
                    outcome,
                    error_code,
                    duration_ms,
                } = run;
                any_failed |= outcome.is_error;
                // 执行器自己会上报它跑完的调用；这里只补报它没执行的调用（审批
                // 门禁拒掉的那些）。
                if !executor_ran[index] {
                    notify(|| {
                        self.hooks.tool_call_finished(
                            call_id,
                            &call.name,
                            &call.arguments,
                            &outcome,
                            duration_ms,
                        )
                    });
                }
                let message = Message::tool_result(
                    call_id.as_str(),
                    outcome.content.clone(),
                    outcome.is_error,
                    now_ms(),
                );
                state.last_message_id = Some(message.id.clone());
                state.events.push(writer.append(
                    state.step_ids(&step_id),
                    EventKind::ToolResult(ToolResultData {
                        call_id: call_id.clone(),
                        message,
                        error_code,
                    }),
                )?);
                if let Some(denial) = &denials[index] {
                    state.events.push(writer.append(
                        state.step_ids(&step_id),
                        EventKind::HookDenied(HookDeniedData {
                            hook: denial.hook.clone(),
                            call: call_id.clone(),
                            tool: call.name.clone(),
                            reason: denial.reason.clone(),
                        }),
                    )?);
                }
                for effect in &outcome.effects {
                    match effect_event(effect) {
                        Some(kind) => {
                            state.events.push(writer.append(EventIds::default(), kind)?);
                        }
                        None => {
                            tracing::warn!(
                                kind = %effect.kind,
                                "a tool asked for an effect the loop does not record"
                            );
                        }
                    }
                }
                if let Some(record) = state
                    .records
                    .iter_mut()
                    .find(|record| record.call_id == *call_id)
                {
                    record.state = if outcome.is_error {
                        ToolCallStatus::Failed
                    } else {
                        ToolCallStatus::Completed
                    };
                }
            }
            state.usage.tool_calls += calls.len() as u32;
            let tool_status = if any_failed {
                RunStatus::Failed
            } else {
                RunStatus::Completed
            };
            let last_seq = writer.last_seq();
            state.events.push(writer.append(
                run_ids.clone(),
                EventKind::RunCheckpoint(checkpoint(
                    last_seq,
                    tool_status,
                    &state.usage,
                    state.records.clone(),
                    state.approvals.clone(),
                    state.last_message_id.clone(),
                )),
            )?);
            state
                .events
                .push(writer.append(state.step_ids(&step_id), EventKind::StepEnded(Empty {}))?);
            state.steps += 1;

            if aborted {
                break (
                    RunStatus::Cancelled,
                    TurnReason::Aborted {
                        by: AbortBy::User,
                        message: None,
                    },
                );
            }

            step_id = StepId::new();
        };

        state.usage.wall_ms = started.elapsed().as_millis() as u64;
        state.events.push(writer.append(
            turn_ids,
            EventKind::TurnEnded(TurnEndedData {
                reason: reason.clone(),
            }),
        )?);
        let last_seq = writer.last_seq();
        state.events.push(writer.append(
            run_ids.clone(),
            EventKind::RunCheckpoint(checkpoint(
                last_seq,
                status,
                &state.usage,
                state.records.clone(),
                state.approvals.clone(),
                state.last_message_id.clone(),
            )),
        )?);
        writer.append(
            run_ids,
            EventKind::RunFinished(RunFinishedData {
                status,
                reason: reason.clone(),
            }),
        )?;
        notify(|| self.hooks.run_finished(status, &state.final_text));

        // 命名是全新 run 之后独立、best-effort 的尾巴：turn 已经落盘，这里的
        // 失败绝不能碰它的结果。
        if is_new_run {
            self.maybe_name_session(writer, header, &state, &step_id)
                .await;
        }

        Ok(RunResult {
            run_id: state.run_id.clone(),
            status,
            reason,
            final_text: state.final_text,
            steps: state.steps,
            tool_calls: state.usage.tool_calls,
            usage: state.usage,
            last_message_id: state.last_message_id,
        })
    }

    /// 把计划装配成一次模型请求；`before_request` 拦截器在发出前改写它。
    fn request(&self, plan: &ContextPlan) -> ModelRequest {
        ModelRequest {
            model: self.model.clone(),
            system: plan.system.clone(),
            messages: plan.messages.clone(),
            tools: plan.tools.clone(),
            temperature: self.temperature,
            max_tokens: self.max_tokens_per_call,
        }
    }

    /// 一次 provider 调用，增量一到就转发给 hooks。
    async fn stream(&self, request: ModelRequest) -> Result<ModelReply> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(AgentError::Cancelled);
        }
        let provider = self.provider.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let task = tokio::spawn(async move { provider.stream(request, tx).await });
        // 暂存已收到的增量，好让取消时仍能记录模型已经说过的话。日志每个 step
        // 只存一条 assistant 消息而不是 token 流，所以部分文本只在 run 停下时
        // 才写。
        let mut text = String::new();
        let mut reasoning = String::new();
        loop {
            // 沉寂的 provider 不会产生可响应的事件，所以取消是在等待时轮询、而
            // 不是每个事件检查一次：被打断的 turn 在一个轮询间隔内就停，而不是
            // 等模型下次恰好说话。
            let event = match tokio::time::timeout(CANCEL_POLL, rx.recv()).await {
                Ok(event) => event,
                Err(_poll) => {
                    if self.cancel.load(Ordering::SeqCst) {
                        task.abort();
                        return Ok(interrupted_reply(text, reasoning));
                    }
                    continue;
                }
            };
            let Some(event) = event else {
                break;
            };
            if self.cancel.load(Ordering::SeqCst) {
                task.abort();
                return Ok(interrupted_reply(text, reasoning));
            }
            match event {
                LlmEvent::TextDelta(delta) => {
                    text.push_str(&delta);
                    notify(|| self.hooks.text_delta(&delta));
                }
                LlmEvent::ReasoningDelta(delta) => {
                    reasoning.push_str(&delta);
                    notify(|| self.hooks.reasoning_delta(&delta));
                }
                LlmEvent::ToolCallStarted { .. }
                | LlmEvent::ToolCallArgsDelta { .. }
                | LlmEvent::Usage(_)
                | LlmEvent::Done(_) => {}
            }
        }
        match task.await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(LlmError::Cancelled)) => Err(AgentError::Cancelled),
            Ok(Err(err)) => Err(AgentError::Provider(err)),
            Err(join) => {
                let detail = format!("provider task failed: {join}");
                Err(AgentError::Provider(LlmError::Transport(detail)))
            }
        }
    }

    /// 新 run 已写完终态事件之后，给会话命名一次。
    ///
    /// 所有失败都被吞掉：标题只是便利功能，不属于 turn 的契约，所以这个函数
    /// 从不返回错误，也绝不改动 run 已经产出的 [`RunResult`]。
    async fn maybe_name_session(
        &self,
        writer: &mut SessionWriter,
        header: &SessionHeader,
        state: &TurnState,
        step_id: &StepId,
    ) {
        let Some(policy) = self.auto_title else {
            return;
        };
        if self.cancel.load(Ordering::SeqCst) {
            tracing::debug!("auto title skipped: the run was cancelled");
            return;
        }
        if state
            .events
            .iter()
            .any(|event| matches!(event.kind, EventKind::SessionTitle(_)))
        {
            return;
        }
        let view = fold(header, &state.events);
        let Some(prompt) = view
            .messages
            .iter()
            .find(|message| message.role == Role::User)
            .map(Message::text)
        else {
            tracing::debug!("auto title skipped: the log holds no user message");
            return;
        };
        let prompt: String = prompt.chars().take(policy.max_input_chars).collect();
        let request = ModelRequest {
            model: self.model.clone(),
            system: Some(format!(
                "You name coding sessions. Reply with one short title in the same language as the user's message, at most {} characters. No quotes, no trailing punctuation, no explanation.",
                policy.max_chars
            )),
            messages: vec![Message::user(prompt, now_ms(), MessageSource::System)],
            tools: Vec::new(),
            temperature: Some(0.0),
            max_tokens: Some(policy.max_tokens),
        };
        // 故意不走 `stream`：起标题没有 hooks、不处理取消，也没有自己的记账。
        let provider = self.provider.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let task = tokio::spawn(async move { provider.stream(request, tx).await });
        while rx.recv().await.is_some() {}
        let reply = match task.await {
            Ok(Ok(reply)) => reply,
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "auto title model call failed");
                return;
            }
            Err(join) => {
                tracing::debug!(error = %join, "auto title provider task failed");
                return;
            }
        };
        let Some(title) = normalize_title(&reply.text, policy.max_chars) else {
            tracing::debug!("auto title skipped: the model returned no usable title");
            return;
        };
        let kind = EventKind::SessionTitle(TitleData {
            title,
            source: "model".to_string(),
        });
        if let Err(err) = writer.append(state.step_ids(step_id), kind) {
            tracing::debug!(error = %err, "auto title event was not written");
        }
    }

    /// 用一条摘要消息替换选中的旧块。
    ///
    /// 先做摘要调用；只有拿到可用文本后才落 `compaction.done` 事件，所以失败的
    /// 摘要不会在日志里留下占位。返回 `None` 表示模型没有给出可用文本。
    async fn compact(
        &self,
        writer: &mut SessionWriter,
        state: &mut TurnState,
        view: &SessionView,
        ids: EventIds,
    ) -> Result<Option<compact::Compaction>> {
        let Some((start, end)) = compact::select_range_by_budget(&view.messages, &self.compaction)
        else {
            return Ok(None);
        };
        let Some(compaction) = compact::compact(
            &self.provider,
            &self.model,
            writer.session_id().as_str(),
            &view.messages[start..end],
            &self.cancel,
        )
        .await?
        else {
            return Ok(None);
        };
        state.events.push(writer.append(
            ids,
            EventKind::CompactionDone(CompactionDoneData {
                compaction_id: compaction.compaction_id.clone(),
                covers: compaction.covers.clone(),
                message: compaction.message.clone(),
            }),
        )?);
        notify(|| {
            self.hooks.compacted(
                &compaction.compaction_id,
                compaction.covered,
                compaction.summary_tokens,
            )
        });
        Ok(Some(compaction))
    }
}

/// 把工具请求的副作用转成循环可以写入的事件。
///
/// 这里只接受工具可能合法拥有的状态事件；其他一切都只记一条 warning 后丢弃，
/// 绝不轻信。
fn effect_event(effect: &ToolEffect) -> Option<EventKind> {
    match effect.kind.as_str() {
        "todo.written" => serde_json::from_value::<TodoWrittenData>(effect.data.clone())
            .ok()
            .map(EventKind::TodoWritten),
        "deliverable.presented" => {
            serde_json::from_value::<DeliverablePresentedData>(effect.data.clone())
                .ok()
                .map(EventKind::DeliverablePresented)
        }
        "task.state" => serde_json::from_value::<TaskStateData>(effect.data.clone())
            .ok()
            .map(EventKind::TaskState),
        "task.handoff" => serde_json::from_value::<TaskHandoffData>(effect.data.clone())
            .ok()
            .map(EventKind::TaskHandoff),
        "task.handoff.result" => {
            serde_json::from_value::<TaskHandoffResultData>(effect.data.clone())
                .ok()
                .map(EventKind::TaskHandoffResult)
        }
        "plan.mode" => serde_json::from_value::<PlanModeData>(effect.data.clone())
            .ok()
            .map(EventKind::PlanMode),
        "goal.changed" => serde_json::from_value::<GoalChangedData>(effect.data.clone())
            .ok()
            .map(EventKind::GoalChanged),
        _ => None,
    }
}

/// goal 的稳定 id：同一会话里同一个 objective 指向同一个 goal，重放时是编辑
/// 它而不是堆出一堆重复项。
fn goal_id_for(session_id: &str, objective: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(session_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(objective.as_bytes());
    format!("goal_{}", &hex::encode(hasher.finalize())[..16])
}

/// agent 本应只在做计划、这些工具却会改工作区（或起进程）。读取、todo 更新与
/// deliverable 保持可用：计划可以在不碰文件的前提下被写下、跟踪和呈现。
fn blocked_in_plan_mode(name: &str, arguments: &Value) -> bool {
    match name {
        "write_file" | "edit_file" | "shell" | "shell_persistent" | "jobs" => true,
        // memory 既能读也是写面：只有读操作在 plan 模式下安全。
        "memory" => !matches!(
            arguments.get("action").and_then(Value::as_str),
            Some("search" | "recall" | "list" | "read")
        ),
        _ => false,
    }
}

/// plan 模式下被拒绝的调用，包装成与其他已完成调用同形的结果。
fn plan_mode_failure(name: &str) -> ToolRun {
    approval_failure(
        &format!(
            "plan mode is read-only: {name} cannot run; write the plan and call exit_plan_mode first"
        ),
        "plan_mode_read_only",
    )
}

/// 依据日志已折叠出的 goal 解析一次 `goal` 调用。
///
/// 工具从不执行；循环写 `goal.changed`，再由正常的结果路径给调用配对结果。
/// 已开始的轮次是继承而不是清零：它数的是这个 goal 已经花掉多少续跑轮次。
fn resolve_goal(
    writer: &mut SessionWriter,
    state: &mut TurnState,
    ids: EventIds,
    session_id: &str,
    call: &ToolCall,
    current: Option<&GoalState>,
) -> Result<ToolRun> {
    let parsed: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    let action = parsed.get("action").and_then(Value::as_str).unwrap_or("");
    let objective = parsed
        .get("objective")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let (goal, rounds, message) = match action {
        "set" => match objective {
            Some(objective) => {
                let goal_id = goal_id_for(session_id, objective);
                let previous = current.filter(|goal| goal.goal_id == goal_id);
                let revision = previous.map(|goal| goal.revision + 1).unwrap_or(1);
                let rounds = previous.map(|goal| goal.rounds_started).unwrap_or(0);
                (
                    Some(GoalData {
                        goal_id,
                        objective: objective.to_string(),
                        revision,
                        status: "active".to_string(),
                    }),
                    rounds,
                    format!("goal set: {objective}"),
                )
            }
            None => {
                return Ok(goal_mode_failure(
                    "goal set needs a non-empty objective",
                    "goal_invalid",
                ))
            }
        },
        "pause" | "resume" => match current {
            Some(goal) => {
                let status = if action == "pause" {
                    "paused"
                } else {
                    "active"
                };
                (
                    Some(GoalData {
                        goal_id: goal.goal_id.clone(),
                        objective: goal.objective.clone(),
                        revision: goal.revision + 1,
                        status: status.to_string(),
                    }),
                    goal.rounds_started,
                    format!("goal {status}: {}", goal.objective),
                )
            }
            None => {
                return Ok(goal_mode_failure(
                    "there is no goal to pause or resume",
                    "goal_missing",
                ))
            }
        },
        "clear" => (None, 0, "goal cleared".to_string()),
        other => {
            return Ok(goal_mode_failure(
                &format!("unknown goal action: {other}"),
                "goal_invalid",
            ))
        }
    };
    state.events.push(writer.append(
        ids,
        EventKind::GoalChanged(GoalChangedData {
            goal,
            rounds_started: rounds,
        }),
    )?);
    Ok(ToolRun {
        outcome: ToolOutcome::ok(message),
        error_code: None,
        duration_ms: 0,
    })
}

/// 无法解析的 `goal` 调用，包装成与其他已完成调用同形的结果。
fn goal_mode_failure(message: &str, code: &str) -> ToolRun {
    ToolRun {
        outcome: ToolOutcome::error(message),
        error_code: Some(code.to_string()),
        duration_ms: 0,
    }
}

/// 审批策略没有放行的调用，包装成与其他已完成工具执行同形的结果，好与它的
/// 宣告配对。
fn approval_failure(message: &str, code: &str) -> ToolRun {
    ToolRun {
        outcome: ToolOutcome::error(message),
        error_code: Some(code.to_string()),
        duration_ms: 0,
    }
}

/// 被事件总线否决的调用，包装成与其他已完成工具执行同形的结果，好与它的宣告
/// 配对，让 fold 看不到缺失的回答。
fn hook_denial_run(reason: &str) -> ToolRun {
    let reason = reason.trim();
    let text = if reason.is_empty() {
        "denied by hook".to_string()
    } else {
        format!("denied by hook: {reason}")
    };
    ToolRun {
        outcome: ToolOutcome::error(text),
        error_code: Some("hook_denied".to_string()),
        duration_ms: 0,
    }
}

/// 审计事件里原因摘要的最大字符数；控制事件大小，也避免整段输出进日志。
const MAX_AUDIT_REASON_CHARS: usize = 512;

/// 把一次拦截点的修改与拒绝写成审计事件；直通（既没修改也没拒绝）不写任何事件。
///
/// 只写字段名、决策码与截断后的原因摘要：不写字段值、完整 prompt 或工具输出。
fn audit_interception(
    writer: &mut SessionWriter,
    state: &mut TurnState,
    ids: EventIds,
    applied: &[AppliedChange],
    denied: Option<&InterceptorDenial>,
    tool: Option<(&CallId, &str)>,
) -> Result<()> {
    for change in applied {
        state.events.push(
            writer.append(
                ids.clone(),
                EventKind::InterceptorApplied(InterceptorAppliedData {
                    plugin_id: change.plugin_id.clone(),
                    point: change.point.as_str().to_string(),
                    fields: change
                        .fields
                        .iter()
                        .map(|field| (*field).to_string())
                        .collect(),
                    call_id: tool.map(|(call_id, _)| call_id.clone()),
                    tool: tool.map(|(_, name)| name.to_string()),
                }),
            )?,
        );
    }
    if let Some(denial) = denied {
        state.events.push(writer.append(
            ids,
            EventKind::InterceptorDenied(InterceptorDeniedData {
                plugin_id: denial.plugin_id.clone(),
                point: denial.point.as_str().to_string(),
                code: denial.code.clone(),
                message: reason_summary(&denial.message),
                call_id: tool.map(|(call_id, _)| call_id.clone()),
                tool: tool.map(|(_, name)| name.to_string()),
            }),
        )?);
    }
    Ok(())
}

/// 审计事件里的原因摘要：去掉首尾空白并截到固定长度。
fn reason_summary(text: &str) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let summary: String = chars.by_ref().take(MAX_AUDIT_REASON_CHARS).collect();
    if chars.next().is_some() {
        format!("{summary}…")
    } else {
        summary
    }
}

/// 一次工具结果写盘前的审计关联：步骤、事件 ID 与调用身份。
struct ToolPostScope<'a> {
    step: u32,
    ids: EventIds,
    call_id: &'a CallId,
    call: &'a ToolCall,
}

/// 在写 `tool.result` 前运行 `tool_post`，返回最终结果并写审计事件。
///
/// `effects` 始终取工具产出的原样；被拒绝时把正文改写成拒绝原因、标记失败，
/// 错误码用拦截器给的决策码。
fn apply_tool_post(
    chain: &InterceptorChain,
    writer: &mut SessionWriter,
    state: &mut TurnState,
    scope: ToolPostScope<'_>,
    run: ToolRun,
) -> Result<ToolRun> {
    let duration_ms = run.duration_ms;
    let intercepted = chain.tool_post(
        scope.step,
        scope.call_id.clone(),
        &scope.call.name,
        &scope.call.arguments,
        run,
    );
    audit_interception(
        writer,
        state,
        scope.ids,
        &intercepted.applied,
        intercepted.denied.as_ref(),
        Some((scope.call_id, scope.call.name.as_str())),
    )?;
    let value = intercepted.value;
    if let Some(denial) = intercepted.denied {
        return Ok(ToolRun {
            outcome: ToolOutcome {
                content: denial.message,
                is_error: true,
                effects: value.effects,
            },
            error_code: Some(denial.code),
            duration_ms,
        });
    }
    Ok(ToolRun {
        outcome: ToolOutcome {
            content: value.content,
            is_error: value.is_error,
            effects: value.effects,
        },
        error_code: value.error_code,
        duration_ms,
    })
}

/// 被 `tool_pre` 拒绝的调用：包装成一条失败结果，与它的宣告配对。
fn interceptor_failure(denial: &InterceptorDenial) -> ToolRun {
    ToolRun {
        outcome: ToolOutcome::error(denial.message.clone()),
        error_code: Some(denial.code.clone()),
        duration_ms: 0,
    }
}

/// `pre_step` / `before_request` 的拒绝：整轮以 `Blocked` 停下。
fn interceptor_blocked(denial: &InterceptorDenial) -> (RunStatus, TurnReason) {
    (
        RunStatus::Failed,
        TurnReason::Blocked {
            message: format!(
                "blocked by interceptor `{}` at {} ({}): {}",
                denial.plugin_id,
                denial.point.as_str(),
                denial.code,
                denial.message
            ),
        },
    )
}

/// 解析一次 `ask_user_question` 调用：请求、等待、回答、结果。
///
/// 工具从不执行。两个 question 事件都在工具结果之前落盘，所以它们之间崩溃时，
/// fold 仍会把问题报告为 pending，续跑的 run 会经通常的修复路径看到缺失的
/// 结果。
async fn resolve_question(
    writer: &mut SessionWriter,
    state: &mut TurnState,
    ids: EventIds,
    asker: Option<&Arc<dyn QuestionAsker>>,
    call_id: &CallId,
    call: &ToolCall,
) -> Result<ToolRun> {
    let started = Instant::now();
    let parsed: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    let question = parsed
        .get("question")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if question.is_empty() {
        return Ok(ToolRun {
            outcome: ToolOutcome::error("ask_user_question needs a non-empty question"),
            error_code: Some("invalid_arguments".to_string()),
            duration_ms: 0,
        });
    }
    let options: Vec<String> = parsed
        .get("options")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let allow_custom = parsed
        .get("allow_custom")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let question_id = drust_session::question_id_for(call_id);
    state.events.push(writer.append(
        ids.clone(),
        EventKind::QuestionRequested(QuestionRequestedData {
            question_id: question_id.clone(),
            question: question.clone(),
            options: options.clone(),
            allow_custom,
            tool_call_id: Some(call_id.clone()),
        }),
    )?);
    let request = QuestionRequest {
        question_id: question_id.clone(),
        question,
        options,
        allow_custom,
    };
    let answer = match asker {
        Some(asker) => asker.ask(&request).await,
        None => QuestionAnswer::Unavailable,
    };
    let by = match &answer {
        QuestionAnswer::Answered(_) | QuestionAnswer::Dismissed => QuestionAnsweredBy::User,
        QuestionAnswer::TimedOut => QuestionAnsweredBy::Timeout,
        QuestionAnswer::Unavailable => QuestionAnsweredBy::Unavailable,
    };
    state.events.push(writer.append(
        ids,
        EventKind::QuestionAnswered(QuestionAnsweredData {
            question_id,
            answer: answer.text(),
            by,
        }),
    )?);
    let duration_ms = started.elapsed().as_millis() as u64;
    let (outcome, error_code) = match answer {
        QuestionAnswer::Answered(text) => (ToolOutcome::ok(text), None),
        QuestionAnswer::Dismissed => (
            ToolOutcome::error("the user dismissed the question without answering"),
            Some("question_dismissed"),
        ),
        QuestionAnswer::TimedOut => (
            ToolOutcome::error("the question timed out before anyone answered"),
            Some("question_timeout"),
        ),
        QuestionAnswer::Unavailable => (
            ToolOutcome::error("no user is available to answer this question"),
            Some("question_unavailable"),
        ),
    };
    Ok(ToolRun {
        outcome,
        error_code: error_code.map(str::to_string),
        duration_ms,
    })
}

/// 一个 turn 运行期间累积的全部状态。
struct TurnState {
    run_id: RunId,
    turn_id: TurnId,
    trace_id: TraceId,
    events: Vec<Event>,
    usage: BudgetUsage,
    steps: u32,
    last_message_id: Option<MessageId>,
    final_text: String,
    records: Vec<ToolCallRecord>,
    approvals: Vec<ApprovalRecord>,
}

impl TurnState {
    fn new(run_id: RunId, turn_id: TurnId, trace_id: TraceId, events: Vec<Event>) -> Self {
        Self {
            run_id,
            turn_id,
            trace_id,
            events,
            usage: BudgetUsage::default(),
            steps: 0,
            last_message_id: None,
            final_text: String::new(),
            records: Vec::new(),
            approvals: Vec::new(),
        }
    }

    /// 只凭日志重建一个未完成 run 的状态。
    fn resume(open: OpenRun, header: &SessionHeader, events: Vec<Event>) -> Self {
        let view = fold(header, &events);
        let final_text = view
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::Assistant)
            .map(|message| message.text())
            .unwrap_or_default();
        Self {
            run_id: open.run_id,
            turn_id: open.turn_id,
            trace_id: open.trace_id,
            events,
            usage: open.usage,
            steps: open.steps,
            last_message_id: view.last_message_id.clone(),
            final_text,
            records: open.records,
            approvals: Vec::new(),
        }
    }

    fn run_ids(&self) -> EventIds {
        EventIds::run(self.run_id.clone(), self.trace_id.clone())
    }

    fn turn_ids(&self) -> EventIds {
        EventIds::turn(
            self.run_id.clone(),
            self.turn_id.clone(),
            self.trace_id.clone(),
        )
    }

    fn step_ids(&self, step: &StepId) -> EventIds {
        EventIds::step(
            self.run_id.clone(),
            self.turn_id.clone(),
            step.clone(),
            self.trace_id.clone(),
        )
    }
}

/// 续跑必须带过来的、未完成 run 的各个部分。
struct OpenRun {
    run_id: RunId,
    turn_id: TurnId,
    trace_id: TraceId,
    usage: BudgetUsage,
    steps: u32,
    records: Vec<ToolCallRecord>,
}

/// 找出一个已开始却从未结束的 run。
fn open_run(events: &[Event]) -> Option<OpenRun> {
    let start = events
        .iter()
        .rposition(|event| matches!(event.kind, EventKind::RunStarted(_)))?;
    let tail = &events[start..];
    if tail
        .iter()
        .any(|event| matches!(event.kind, EventKind::RunFinished(_)))
    {
        return None;
    }
    let run_id = events[start].ids.run_id.clone()?;
    let trace_id = events[start].ids.trace_id.clone()?;
    let turn_id = tail.iter().find_map(|event| event.ids.turn_id.clone())?;
    let usage = tail
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::RunCheckpoint(data) => Some(BudgetUsage {
                input_tokens: data.budgets.input_tokens,
                output_tokens: data.budgets.output_tokens,
                cost_usd: data.budgets.cost_usd,
                tool_calls: data.budgets.tool_calls,
                wall_ms: data.budgets.wall_ms,
            }),
            _ => None,
        })
        .unwrap_or_default();
    let steps = tail
        .iter()
        .filter(|event| matches!(event.kind, EventKind::StepStarted(_)))
        .count() as u32;
    let records = tail
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::RunCheckpoint(data) => Some(data.tool_calls.clone()),
            _ => None,
        })
        .unwrap_or_default();
    Some(OpenRun {
        run_id,
        turn_id,
        trace_id,
        usage,
        steps,
        records,
    })
}

/// 把预算停止原因映射成 `run.finished` 的 turn 原因。
fn budget_reason(stop: BudgetStop, limits: &BudgetLimits, steps: u32) -> TurnReason {
    match stop {
        BudgetStop::Steps => TurnReason::MaxSteps {
            limit: limits.max_steps.unwrap_or(steps),
        },
        BudgetStop::Tokens => TurnReason::MaxTokens {
            limit: limits.max_tokens,
        },
        BudgetStop::Wall => TurnReason::Error {
            message: "the wall-clock budget ran out".to_string(),
            code: Some("budget_exceeded".to_string()),
        },
        BudgetStop::Cost => TurnReason::Error {
            message: "the cost budget ran out".to_string(),
            code: Some("budget_exceeded".to_string()),
        },
    }
}

/// 被取消的 provider 调用报告的回复：已经到达的文本、没有工具调用（工具调用
/// 只会被解析到一半）、以及 `aborted` 的 finish reason。
///
/// 循环把它当普通回复看待，所以被取消的 step 在模型已说过话时仍写
/// `assistant.message`，没说话时就不写——正是日志契约规定的规则。
fn interrupted_reply(text: String, reasoning: String) -> ModelReply {
    ModelReply {
        text,
        reasoning,
        tool_calls: Vec::new(),
        finish_reason: FinishReason::Aborted,
        usage: None,
    }
}

/// 把 agent 错误映射成 run 的终态与 turn 的停止原因。
fn failure(err: AgentError) -> (RunStatus, TurnReason) {
    match err {
        AgentError::Cancelled => (
            RunStatus::Cancelled,
            TurnReason::Aborted {
                by: AbortBy::User,
                message: None,
            },
        ),
        other => (
            RunStatus::Failed,
            TurnReason::Error {
                message: other.to_string(),
                code: Some("provider_error".to_string()),
            },
        ),
    }
}

/// 用当前用量与在飞记录组装一条 `run.checkpoint` 数据。
fn checkpoint(
    last_seq: u64,
    status: RunStatus,
    usage: &BudgetUsage,
    tool_calls: Vec<ToolCallRecord>,
    approvals: Vec<ApprovalRecord>,
    last_message_id: Option<MessageId>,
) -> RunCheckpointData {
    RunCheckpointData {
        last_seq,
        status,
        budgets: Budgets {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cost_usd: usage.cost_usd,
            tool_calls: usage.tool_calls,
            wall_ms: usage.wall_ms,
        },
        tool_calls,
        approvals,
        last_message_id,
    }
}
