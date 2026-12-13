//! The loop itself.
//!
//! One turn is: a user message, then steps until the model stops asking for
//! tools. Each step is one model call and, if it asks for tools, one batch of
//! tool calls. Every landed event is appended to the log before the next
//! decision is made, so a crash always leaves a replayable prefix.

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
    FinishReason, GoalState, HookDeniedData, MessageData, QuestionAnsweredBy, QuestionAnsweredData,
    QuestionRequestedData, RunCheckpointData, RunFinishedData, RunStartedData, RunStatus,
    SessionHeader, SessionView, SessionWriter, ToolCallData, ToolCallRecord, ToolCallStatus,
    ToolResultData, TurnEndedData, TurnReason,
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
use crate::question::{QuestionAnswer, QuestionAsker, QuestionRequest};
use crate::title::{normalize_title, TitlePolicy};

/// What one run produced.
#[derive(Debug, Clone)]
pub struct RunResult {
    /// Run id, also carried by every event of the run.
    pub run_id: RunId,
    /// Terminal status.
    pub status: RunStatus,
    /// Why the turn stopped.
    pub reason: TurnReason,
    /// Last assistant text of the turn.
    pub final_text: String,
    /// Model calls made.
    pub steps: u32,
    /// Tool calls executed.
    pub tool_calls: u32,
    /// Accounting.
    pub usage: BudgetUsage,
    /// Last durable message.
    pub last_message_id: Option<MessageId>,
}

/// How often a running provider stream re-checks the cancellation flag.
///
/// Streaming waits on the provider, so there is no event to react to when the
/// model stalls; polling bounds how long an interrupted turn can keep talking.
const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Drives one session through one turn at a time.
pub struct AgentLoop {
    provider: Arc<dyn LlmProvider>,
    model: String,
    tools: Registry,
    system: Option<String>,
    limits: BudgetLimits,
    hooks: Arc<dyn RunHooks>,
    /// Policy hooks consulted after approval and before execution.
    event_bus: Arc<EventBus>,
    approval: ApprovalPolicy,
    temperature: Option<f32>,
    max_tokens_per_call: Option<u32>,
    compaction: CompactionPolicy,
    /// How oversized tool results are shortened before a model call.
    prune: compact::PrunePolicy,
    auto_title: Option<TitlePolicy>,
    cancel: Arc<AtomicBool>,
    /// How this loop runs tool calls; None means the built-in executor.
    executor: Option<Arc<dyn ToolExecutor>>,
    /// OS-level confinement handed to every tool call.
    sandbox: Option<Arc<dyn drust_sandbox::Sandbox>>,
    /// Volatile per-turn environment, sent with the newest user message only.
    turn_context: Option<String>,
    /// Who can answer `ask_user_question`; None means nobody can.
    question_asker: Option<Arc<dyn QuestionAsker>>,
    /// Start each new turn in plan mode (read-only until `exit_plan_mode`).
    plan_mode: bool,
}

impl AgentLoop {
    /// Build a loop around a provider, a model id, and a tool registry.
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
        }
    }

    /// Set the system prompt sent with every request.
    pub fn with_system(mut self, system: Option<String>) -> Self {
        self.system = system;
        self
    }

    /// Set the budget caps.
    pub fn with_limits(mut self, limits: BudgetLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Set the observer.
    pub fn with_hooks(mut self, hooks: Arc<dyn RunHooks>) -> Self {
        self.hooks = hooks;
        self
    }

    /// Set the policy bus consulted for every tool call after approval and
    /// before execution.
    ///
    /// A handler may veto a call; a veto never executes the tool and is
    /// recorded as a failed `tool.result` plus a `hook.denied` event.
    pub fn with_event_bus(mut self, bus: Arc<EventBus>) -> Self {
        self.event_bus = bus;
        self
    }

    /// Replace how this loop runs a step's tool calls.
    pub fn with_executor(mut self, executor: Arc<dyn ToolExecutor>) -> Self {
        self.executor = Some(executor);
        self
    }

    /// The executor for this loop: the injected one, or the native default.
    ///
    /// The default is built on demand so it observes the hooks the loop has by
    /// the time it runs, whichever order the builders were called in.
    fn resolve_executor(&self) -> Arc<dyn ToolExecutor> {
        match &self.executor {
            Some(executor) => Arc::clone(executor),
            None => Arc::new(
                NativeExecutor::new(self.tools.clone()).with_hooks(Arc::clone(&self.hooks)),
            ),
        }
    }

    /// Confine every tool call to an OS-level sandbox.
    pub fn with_sandbox(mut self, sandbox: Arc<dyn drust_sandbox::Sandbox>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// The per-call context: working directory, cancel flag, and sandbox.
    fn tool_context(&self, cwd: &str) -> ToolContext {
        let ctx = ToolContext::with_cancel_flag(cwd, Arc::clone(&self.cancel));
        match &self.sandbox {
            Some(sandbox) => ctx.with_sandbox(Arc::clone(sandbox)),
            None => ctx,
        }
    }

    /// Set what happens when a tool asks for approval.
    pub fn with_approval(mut self, policy: ApprovalPolicy) -> Self {
        self.approval = policy;
        self
    }

    /// Set sampling temperature.
    pub fn with_temperature(mut self, temperature: Option<f32>) -> Self {
        self.temperature = temperature;
        self
    }

    /// Cap completion tokens per model call.
    pub fn with_max_tokens_per_call(mut self, max_tokens: Option<u32>) -> Self {
        self.max_tokens_per_call = max_tokens;
        self
    }

    /// Set when this loop compacts, and how much it keeps.
    pub fn with_compaction(mut self, policy: CompactionPolicy) -> Self {
        self.compaction = policy;
        self
    }

    /// Set how oversized tool results are shortened before a call.
    ///
    /// Pruning is a request-only rewrite: the log keeps the full text, and the
    /// model sees the head and tail of a result that no longer fits.
    pub fn with_prune_policy(mut self, policy: compact::PrunePolicy) -> Self {
        self.prune = policy;
        self
    }

    /// Name a new session automatically once its first run finishes.
    ///
    /// The title costs one extra model call on that run and lands as a
    /// `session.title` event after `run.finished`. It never changes the run's
    /// result: a failed or unusable call is simply skipped.
    pub fn with_auto_title(mut self, policy: TitlePolicy) -> Self {
        self.auto_title = Some(policy);
        self
    }

    /// A handle another task can flip to stop the run.
    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// Attach volatile environment (cwd, local time) to the next run.
    ///
    /// The text is sent with the newest user message of every step and is never
    /// written to the log, so the system prompt stays cacheable.
    pub fn with_turn_context(mut self, context: impl Into<String>) -> Self {
        self.turn_context = Some(context.into());
        self
    }

    /// Set who answers questions asked through `ask_user_question`.
    ///
    /// Without an asker every question fails closed with `question_unavailable`.
    pub fn with_question_asker(mut self, asker: Arc<dyn QuestionAsker>) -> Self {
        self.question_asker = Some(asker);
        self
    }

    /// Start each new turn in plan mode: reads are allowed, mutations are not.
    ///
    /// The switch is recorded as a `plan.mode` event before the first step, so a
    /// crash or resume sees the same mode the model saw. The loop leaves plan
    /// mode when a tool records `plan.mode = execute` (the `exit_plan_mode`
    /// tool), and the next turn starts in plan mode again when this is set.
    pub fn with_plan_mode(mut self, plan_mode: bool) -> Self {
        self.plan_mode = plan_mode;
        self
    }

    /// Ask the run to stop at the next safe boundary.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Run one turn against the session behind the writer.
    pub async fn run(&self, writer: &mut SessionWriter, prompt: &str) -> Result<RunResult> {
        if prompt.trim().is_empty() {
            return Err(AgentError::EmptyPrompt);
        }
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

        // Plan mode is recorded before the first step so the model and a
        // resumed run both see the same switch. A session already in plan mode
        // is not switched again: the mode is state, not a per-turn counter.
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

        self.drive(writer, &header, state, started, true).await
    }

    /// Continue the run the log says is still open, without a new prompt.
    ///
    /// Nothing is rewritten: the new events simply continue the open run's
    /// sequence. Calls the checkpoint still lists as in flight are finished
    /// first — re-run under their recorded idempotency key when no result
    /// landed, skipped when one did — so a resume never repeats a side effect
    /// the log already records. Calls the checkpoint knows nothing about stay
    /// unanswered; the fold turns them into repair messages the model can read.
    pub async fn resume(&self, writer: &mut SessionWriter) -> Result<RunResult> {
        let started = Instant::now();
        let (header, events) = self.load(writer)?;
        let open = open_run(&events).ok_or(AgentError::NothingToResume)?;
        let mut state = TurnState::resume(open, &header, events);
        notify(|| self.hooks.run_started(&state.run_id));
        self.recover_orphaned_calls(writer, &header, &mut state)
            .await?;
        self.drive(writer, &header, state, started, false).await
    }

    /// Read the header and every event already on disk.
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

    /// Finish the calls the last checkpoint listed as still in flight.
    ///
    /// The checkpoint, not the raw `tool.call` stream, is the authority on what
    /// was open: a `pending` or `running` record whose call has no
    /// `tool.result` is a call whose side effect may or may not have landed.
    /// It is re-run with the idempotency key the checkpoint carries, so a host
    /// that honours the key executes it at most once across a crash. A call the
    /// log already answered — or a record that finished before the crash — is
    /// never touched again: the recorded result stands.
    ///
    /// A call that still needs approval is re-run only when the policy allows
    /// it or the log already recorded an `allowed` decision for it. Otherwise
    /// it stays unanswered and the fold hands the model a repair message, which
    /// is safer than silently bypassing the approval gate.
    async fn recover_orphaned_calls(
        &self,
        writer: &mut SessionWriter,
        header: &SessionHeader,
        state: &mut TurnState,
    ) -> Result<()> {
        // Every call the log already answered, and how it ended. A checkpoint
        // can lag behind the log (the process died between the `tool.result`
        // and the checkpoint that closes the call), so an answered record is
        // reconciled here and never executed again.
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
        // A checkpoint written before keys existed carries records without
        // one. Stamp the key each call would have had, so a retry — and every
        // later resume — is deduplicable on the same terms as a fresh call and
        // finished records keep the key too.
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
        // Record index, the envelope the original `tool.call` used (so the
        // result lands in the same step), and the call itself.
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
        // The bus vets recovered calls on the same terms as fresh ones. A
        // denial that already landed has a result and is never collected
        // here, so only a crash between the announcement and the denial
        // reaches this check; the call is answered, not executed.
        let mut runnable: Vec<(usize, EventIds, CallId, ToolCall)> = Vec::new();
        for entry in recover {
            let (index, ref ids, ref call_id, ref call) = entry;
            let event = ToolCallEvent {
                tool: call.name.as_str(),
                call_id,
                arguments: call.arguments.as_str(),
            };
            match self.event_bus.veto(&event) {
                None => runnable.push(entry),
                Some(denial) => {
                    let run = hook_denial_run(&denial.reason);
                    let message = Message::tool_result(
                        call_id.as_str(),
                        run.outcome.content.clone(),
                        run.outcome.is_error,
                        now_ms(),
                    );
                    state.last_message_id = Some(message.id.clone());
                    state.events.push(writer.append(
                        ids.clone(),
                        EventKind::ToolResult(ToolResultData {
                            call_id: call_id.clone(),
                            message,
                            error_code: run.error_code,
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
        for ((index, ids, call_id, _call), run) in runnable.iter().zip(executed) {
            let Some(run) = run else {
                // Cancelled before this one ran; it stays open for a later resume.
                continue;
            };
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

    /// Whether a call that needs approval may run again while resuming.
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

    /// Drive steps until the turn stops, writing every event as it lands.
    async fn drive(
        &self,
        writer: &mut SessionWriter,
        header: &SessionHeader,
        mut state: TurnState,
        started: Instant,
        is_new_run: bool,
    ) -> Result<RunResult> {
        let run_ids = state.run_ids();
        let turn_ids = state.turn_ids();
        let session_id = writer.session_id().as_str().to_string();
        let mut step_id = StepId::new();
        // One compaction attempt per run: a model that keeps returning nothing
        // usable must not cost a summarisation call on every step.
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

            // One step: checkpoint, model call, assistant message, tools.
            state
                .events
                .push(writer.append(state.step_ids(&step_id), EventKind::StepStarted(Empty {}))?);
            notify(|| self.hooks.step_started(state.steps));
            let mut view = fold(header, &state.events);
            // Plan mode is read-only: the gate below refuses mutating calls
            // until a tool records `plan.mode = execute`. Reading the folded
            // state every step means an exit within this run takes effect on
            // the very next step, not the next turn.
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
            // Once the request would be too large, replace the oldest stretch of
            // the transcript with a summary and rebuild the plan from the log.
            if !compaction_suspended && plan.estimated_tokens > self.compaction.threshold_tokens {
                // Cheap first: shorten the tool results the model has already
                // read past. The log keeps them whole, so nothing is lost and
                // this costs no model call. Only if the request is still too
                // large does a summarising compaction run.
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
            let call_started = Instant::now();
            let reply = match self.stream(&plan).await {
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

            let mut calls: Vec<(CallId, ToolCall)> = Vec::new();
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
                parts.push(Part::ToolCall {
                    id: call_id.as_str().to_string(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                });
                calls.push((call_id, call.clone()));
            }

            if !parts.is_empty() {
                let message = Message::assistant(
                    parts,
                    now_ms(),
                    MessageSource::Model {
                        provider: self.provider.name().to_string(),
                        model: self.model.clone(),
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

            // Announce every call before running any of them.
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
                    // The key outlives the call: a resume that finds the result
                    // already landed ignores it, and one that has to re-run the
                    // call reuses it so a host can deduplicate the side effect.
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
            // Approval gate. A call that needs approval is asked about in call
            // order, one at a time, and a call that is not allowed still gets a
            // paired tool result so the fold sees no missing answer.
            let mut outcomes: Vec<Option<ToolRun>> = vec![None; calls.len()];
            let mut runnable: Vec<usize> = Vec::new();
            for (index, (call_id, call)) in calls.iter().enumerate() {
                // The goal tool carries no side effect of its own: the loop
                // owns the goal state, so the call is answered here against
                // the folded goal rather than executed by a tool.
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
                // Questions are answered before the approval gate: asking a
                // human is not a side effect. The wait happens here, while the
                // call is still pending, so the log records both halves of it.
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
            // Policy veto: the bus sees each call that passed the approval
            // gate and the plan-mode check, one last time before anything
            // executes. A denial is final for this step: the call is never
            // handed to the executor, and its result is paired below like any
            // other failed call.
            let mut denials: Vec<Option<Denial>> = vec![None; calls.len()];
            let mut allowed: Vec<usize> = Vec::with_capacity(runnable.len());
            for index in runnable {
                let (call_id, call) = &calls[index];
                let event = ToolCallEvent {
                    tool: call.name.as_str(),
                    call_id,
                    arguments: call.arguments.as_str(),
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
                let ToolRun {
                    outcome,
                    error_code,
                    duration_ms,
                } = run;
                any_failed |= outcome.is_error;
                // The executor reports its own finishes; only calls it did not
                // run (those the approval gate rejected) are reported here.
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

        // Naming is a separate, best-effort tail on a brand-new run: the turn
        // has already landed, so a failure here must not touch its result.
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

    /// One provider call, forwarding deltas to the hooks as they arrive.
    async fn stream(&self, plan: &ContextPlan) -> Result<ModelReply> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(AgentError::Cancelled);
        }
        let request = ModelRequest {
            model: self.model.clone(),
            system: plan.system.clone(),
            messages: plan.messages.clone(),
            tools: plan.tools.clone(),
            temperature: self.temperature,
            max_tokens: self.max_tokens_per_call,
        };
        let provider = self.provider.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let task = tokio::spawn(async move { provider.stream(request, tx).await });
        // Deltas seen so far, kept so a cancel can still record what the model
        // already said. The log stores one assistant message per step, not the
        // token stream, so the partial text is only written when the run stops.
        let mut text = String::new();
        let mut reasoning = String::new();
        loop {
            // A provider that has gone quiet produces no event to react to, so
            // cancellation is polled while waiting rather than checked per
            // event: an interrupted turn stops within one poll interval, not
            // whenever the model happens to say something next.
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

    /// Name the session once, after a new run already wrote its terminal events.
    ///
    /// Every failure is swallowed: a title is a convenience, not part of a
    /// turn's contract, so this never returns an error and never alters the
    /// [`RunResult`] the run already produced.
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
        // Deliberately not `stream`: naming carries no hooks, no cancellation
        // handling, and no accounting of its own.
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

    /// Replace the selected older block with one summary message.
    ///
    /// The summary call comes first; the `compaction.done` event lands only once
    /// usable text is in hand, so a failed summarisation leaves no placeholder in
    /// the log. A `None` result means the model returned nothing usable.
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

/// Turn a tool's requested effect into an event the loop may write.
///
/// Only state events a tool could legitimately own are accepted here; anything
/// else is dropped with a warning rather than trusted.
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

/// Stable id for a goal: the same objective in the same session names the same
/// goal, so a replay edits it instead of piling up duplicates.
fn goal_id_for(session_id: &str, objective: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(session_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(objective.as_bytes());
    format!("goal_{}", &hex::encode(hasher.finalize())[..16])
}

/// Tools that would change the workspace (or start a process) while the agent
/// is supposed to be planning. Reads, todo updates and deliverables stay
/// available: a plan is written, tracked and presented without touching files.
fn blocked_in_plan_mode(name: &str, arguments: &Value) -> bool {
    match name {
        "write_file" | "edit_file" | "shell" | "shell_persistent" | "jobs" => true,
        // Memory is both a read and a write surface; only its reads are safe.
        "memory" => !matches!(
            arguments.get("action").and_then(Value::as_str),
            Some("search" | "recall" | "list" | "read")
        ),
        _ => false,
    }
}

fn plan_mode_failure(name: &str) -> ToolRun {
    approval_failure(
        &format!(
            "plan mode is read-only: {name} cannot run; write the plan and call exit_plan_mode first"
        ),
        "plan_mode_read_only",
    )
}

/// Resolve one `goal` call against the goal already folded from the log.
///
/// The tool is never executed; the loop writes `goal.changed` and the normal
/// result path pairs the call. Rounds started are carried over, not reset: they
/// count how many continuation rounds were already spent on this goal.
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

/// A `goal` call that cannot be resolved, shaped like any other finished call.
fn goal_mode_failure(message: &str, code: &str) -> ToolRun {
    ToolRun {
        outcome: ToolOutcome::error(message),
        error_code: Some(code.to_string()),
        duration_ms: 0,
    }
}

/// A call the approval policy did not let run, shaped like any other finished
/// tool execution so it can be paired with its announcement.
fn approval_failure(message: &str, code: &str) -> ToolRun {
    ToolRun {
        outcome: ToolOutcome::error(message),
        error_code: Some(code.to_string()),
        duration_ms: 0,
    }
}

/// A call the event bus vetoed, shaped like any other finished tool execution
/// so it is paired with its announcement and the fold sees no missing answer.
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

/// Resolve one `ask_user_question` call: request, wait, answer, result.
///
/// The tool is never executed. Both question events land before the tool result
/// so a crash between them leaves a question the fold still reports as pending,
/// and a resumed run sees the missing result through the usual repair path.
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

/// Everything one turn accumulates while it runs.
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

    /// Rebuild the state of an open run from the log alone.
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

/// The parts of an unfinished run that a resume has to carry forward.
struct OpenRun {
    run_id: RunId,
    turn_id: TurnId,
    trace_id: TraceId,
    usage: BudgetUsage,
    steps: u32,
    records: Vec<ToolCallRecord>,
}

/// Find a run that started and never finished.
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

/// The reply a cancelled provider call reports: whatever text already arrived,
/// no tool calls (they would be half-parsed), and an `aborted` finish reason.
///
/// The loop sees this like any other reply, so a cancelled step still writes
/// its `assistant.message` when the model had said something and writes none
/// when it had not — exactly the rule the log contract states.
fn interrupted_reply(text: String, reasoning: String) -> ModelReply {
    ModelReply {
        text,
        reasoning,
        tool_calls: Vec::new(),
        finish_reason: FinishReason::Aborted,
        usage: None,
    }
}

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
