//! The loop itself.
//!
//! One turn is: a user message, then steps until the model stops asking for
//! tools. Each step is one model call and, if it asks for tools, one batch of
//! tool calls. Every landed event is appended to the log before the next
//! decision is made, so a crash always leaves a replayable prefix.

use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;

use drust_core::{
    now_ms, CallId, Message, MessageId, MessageSource, Part, Role, RunId, StepId, TraceId, TurnId,
};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall};
use drust_session::event::{CompactionDoneData, TitleData};
use drust_session::{
    fold, read_session, AbortBy, ApprovalDecidedData, ApprovalOutcome, ApprovalRecord,
    ApprovalRequestedData, AssistantMessageData, Budgets, Empty, Event, EventIds, EventKind,
    FinishReason, MessageData, RunCheckpointData, RunFinishedData, RunStartedData, RunStatus,
    SessionHeader, SessionView, SessionWriter, ToolCallData, ToolCallRecord, ToolCallStatus,
    ToolResultData, TurnEndedData, TurnReason,
};
use drust_tools::{Registry, ToolContext, ToolError, ToolOutcome};

use crate::approval::{approval_id_for, ApprovalPolicy, ApprovalRequest};
use crate::budget::{BudgetLimits, BudgetStop, BudgetUsage};
use crate::compact::{self, CompactionPolicy};
use crate::context::{self, ContextPlan};
use crate::error::{AgentError, Result};
use crate::hooks::{NoopHooks, RunHooks};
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
    approval: ApprovalPolicy,
    temperature: Option<f32>,
    max_tokens_per_call: Option<u32>,
    compaction: CompactionPolicy,
    auto_title: Option<TitlePolicy>,
    cancel: Arc<AtomicBool>,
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
            approval: ApprovalPolicy::default(),
            temperature: None,
            max_tokens_per_call: None,
            compaction: CompactionPolicy::default(),
            auto_title: None,
            cancel: Arc::new(AtomicBool::new(false)),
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

        self.drive(writer, &header, state, started, true).await
    }

    /// Continue the run the log says is still open, without a new prompt.
    ///
    /// Nothing is rewritten: the new events simply continue the open run's
    /// sequence. Calls that never got a result stay unanswered; the fold turns
    /// them into repair messages the model can read.
    pub async fn resume(&self, writer: &mut SessionWriter) -> Result<RunResult> {
        let started = Instant::now();
        let (header, events) = self.load(writer)?;
        let open = open_run(&events).ok_or(AgentError::NothingToResume)?;
        let state = TurnState::resume(open, &header, events);
        notify(|| self.hooks.run_started(&state.run_id));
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

            let mut plan = context::plan(&view, &self.tools, self.system.as_deref());
            // Once the request would be too large, replace the oldest stretch of
            // the transcript with a summary and rebuild the plan from the log.
            if !compaction_suspended
                && plan.estimated_tokens > self.compaction.threshold_tokens
                && compact::select_range(&plan.messages, &self.compaction).is_some()
            {
                let ids = state.step_ids(&step_id);
                match self.compact(writer, &mut state, &view, ids).await {
                    Ok(Some(_)) => {
                        view = fold(header, &state.events);
                        plan = context::plan(&view, &self.tools, self.system.as_deref());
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
                    idempotency_key: None,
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
                let parsed: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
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
            let runnable_calls: Vec<(CallId, ToolCall)> =
                runnable.iter().map(|index| calls[*index].clone()).collect();
            let executed = self.execute(&runnable_calls, &cwd).await;
            for (slot, index) in runnable.iter().enumerate() {
                outcomes[*index] = executed[slot].clone();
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
                notify(|| {
                    self.hooks.tool_call_finished(
                        call_id,
                        &call.name,
                        &call.arguments,
                        &outcome,
                        duration_ms,
                    )
                });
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
        let Some((start, end)) = compact::select_range(&view.messages, &self.compaction) else {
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

    /// Run one batch of calls, overlapping only runs of parallel-safe tools.
    /// A None result means the run was cancelled before that call started.
    async fn execute(&self, calls: &[(CallId, ToolCall)], cwd: &str) -> Vec<Option<ToolRun>> {
        let mut outcomes: Vec<Option<ToolRun>> = calls.iter().map(|_| None).collect();
        let mut index = 0;
        while index < calls.len() {
            if self.cancel.load(Ordering::SeqCst) {
                return outcomes;
            }
            let parallel = self.tools.parallel_safe(&calls[index].1.name);
            let mut end = index + 1;
            if parallel {
                while end < calls.len() && self.tools.parallel_safe(&calls[end].1.name) {
                    end += 1;
                }
            }
            let futures: Vec<_> = calls[index..end]
                .iter()
                .map(|(call_id, call)| {
                    let ctx = ToolContext::with_cancel_flag(cwd.to_string(), self.cancel.clone());
                    let name = call.name.clone();
                    let arguments = call.arguments.clone();
                    let call_id = call_id.clone();
                    async move {
                        notify(|| self.hooks.tool_call_started(&call_id, &name, &arguments));
                        let started = Instant::now();
                        let (outcome, error_code) =
                            run_tool(&self.tools, &name, &arguments, &ctx).await;
                        ToolRun {
                            outcome,
                            error_code,
                            duration_ms: started.elapsed().as_millis() as u64,
                        }
                    }
                })
                .collect();
            let batch = futures::future::join_all(futures).await;
            for (offset, outcome) in batch.into_iter().enumerate() {
                outcomes[index + offset] = Some(outcome);
            }
            index = end;
        }
        outcomes
    }
}

/// One finished tool execution: what came back, why it failed, and how long
/// it took. Bundled so the parallel batch result stays readable.
#[derive(Clone)]
struct ToolRun {
    outcome: ToolOutcome,
    error_code: Option<String>,
    duration_ms: u64,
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

/// Never let an observer break a run.
fn notify(action: impl FnOnce()) {
    let _ = std::panic::catch_unwind(AssertUnwindSafe(action));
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

/// Run one tool, turning every failure into a result the model can read.
async fn run_tool(
    tools: &Registry,
    name: &str,
    arguments: &str,
    ctx: &ToolContext,
) -> (ToolOutcome, Option<String>) {
    let args: Value = match serde_json::from_str(arguments) {
        Ok(args) => args,
        Err(err) => {
            return (
                ToolOutcome::error(format!("tool arguments are not valid JSON: {err}")),
                Some("invalid_arguments".to_string()),
            );
        }
    };
    match tools.call(name, args, ctx).await {
        Ok(outcome) => {
            let code = outcome.is_error.then(|| "tool_error".to_string());
            (outcome, code)
        }
        Err(err) => (ToolOutcome::error(err.to_string()), Some(error_code(&err))),
    }
}

fn error_code(err: &ToolError) -> String {
    match err {
        ToolError::InvalidArgs(_) => "invalid_arguments",
        ToolError::Unknown(_) => "unknown_tool",
        ToolError::Duplicate(_) => "duplicate_tool",
        ToolError::NotFound(_) => "not_found",
        ToolError::Io(_) => "io",
        ToolError::Denied(_) => "denied",
        ToolError::Timeout(_) => "timeout",
        ToolError::Cancelled => "cancelled",
    }
    .to_string()
}
