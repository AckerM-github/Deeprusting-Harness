//! The event stream a desktop draws: the loop's callbacks as JSON.
//!
//! The session log is the record of what happened; this stream is how it
//! arrives. It carries no state of its own, so a dropped event never costs a
//! turn — the log can always be re-read to rebuild the view.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use drust_agent::{ContextPlan, RunHooks};
use drust_core::{now_ms, CallId, Message, Part, Role, RunId};
use drust_runtime::drust_llm::ModelReply;
use drust_runtime::drust_session::{AbortBy, RunStatus, TurnReason};
use drust_runtime::drust_team::AgentProgress;
use drust_runtime::drust_tools::ToolOutcome;
use serde::Serialize;
use tokio::sync::mpsc::UnboundedSender;

/// One message as a UI needs it: flattened text, calls, and flags.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiMessage {
    /// Conversation role.
    pub role: String,
    /// Text parts joined with a blank line.
    pub text: String,
    /// Reasoning text, when the model produced some.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// Tool calls the assistant asked for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<UiToolCall>,
    /// For a tool result, the call it answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Whether a tool result is an error.
    #[serde(skip_serializing_if = "is_false")]
    pub is_error: bool,
    /// Creation time, epoch milliseconds.
    pub created_at: i64,
}

impl UiMessage {
    /// Flatten a durable message for display.
    pub fn from_message(message: &Message) -> Self {
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut tool_calls = Vec::new();
        for part in &message.content {
            match part {
                Part::Text { text: value } => {
                    if !text.is_empty() {
                        text.push_str("\n\n");
                    }
                    text.push_str(value);
                }
                Part::Reasoning { text: value } => {
                    if !reasoning.is_empty() {
                        reasoning.push_str("\n\n");
                    }
                    reasoning.push_str(value);
                }
                Part::ToolCall {
                    id,
                    name,
                    arguments,
                } => tool_calls.push(UiToolCall {
                    id: id.as_str().to_string(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                }),
                Part::Image { .. } => {}
            }
        }
        Self {
            role: role_name(message.role).to_string(),
            text,
            reasoning: if reasoning.is_empty() {
                None
            } else {
                Some(reasoning)
            },
            tool_calls,
            tool_call_id: message
                .tool_call_id
                .as_ref()
                .map(|id| id.as_str().to_string()),
            is_error: message.is_error,
            created_at: message.created_at,
        }
    }
}

/// One tool call inside a message.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiToolCall {
    /// Call id the result will answer.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Raw argument JSON, exactly as the model produced it.
    pub arguments: String,
}

/// Why a turn stopped, in the shape a UI switches on.
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum UiTurnReason {
    /// The model finished answering.
    Completed,
    /// A human or the process stopped the turn.
    Aborted {
        /// Who stopped it.
        by: String,
        /// Optional detail.
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Something failed.
    Error {
        /// Human-readable failure.
        message: String,
        /// Stable code.
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// The step budget ran out.
    MaxSteps {
        /// Configured limit.
        limit: u32,
    },
    /// The token budget ran out.
    MaxTokens {
        /// Configured limit.
        #[serde(skip_serializing_if = "Option::is_none", rename = "limit")]
        limit: Option<u64>,
    },
    /// A policy blocked the turn.
    Blocked {
        /// Why.
        message: String,
    },
}

impl UiTurnReason {
    /// Project a durable turn reason.
    pub fn from_reason(reason: &TurnReason) -> Self {
        match reason {
            TurnReason::Completed => Self::Completed,
            TurnReason::Aborted { by, message } => Self::Aborted {
                by: abort_by(*by).to_string(),
                message: message.clone(),
            },
            TurnReason::Error { message, code } => Self::Error {
                message: message.clone(),
                code: code.clone(),
            },
            TurnReason::MaxSteps { limit } => Self::MaxSteps { limit: *limit },
            TurnReason::MaxTokens { limit } => Self::MaxTokens { limit: *limit },
            TurnReason::Blocked { message } => Self::Blocked {
                message: message.clone(),
            },
        }
    }
}

/// Everything a running turn reports, in order.
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum TurnEvent {
    /// A run began in a session.
    TurnStarted {
        /// Session the run belongs to.
        session_id: String,
        /// Run id.
        run_id: String,
    },
    /// Streaming assistant text.
    TextDelta {
        /// Appended text.
        text: String,
    },
    /// Streaming reasoning text.
    ReasoningDelta {
        /// Appended text.
        text: String,
    },
    /// One durable assistant message.
    AssistantMessage {
        /// The message.
        message: UiMessage,
    },
    /// A tool is about to run.
    ToolCallStarted {
        /// Call id.
        call_id: String,
        /// Tool name.
        name: String,
        /// Raw argument JSON.
        arguments: String,
    },
    /// A tool returned.
    ToolFinished {
        /// Call id.
        call_id: String,
        /// Tool name.
        name: String,
        /// Whether the tool failed.
        is_error: bool,
        /// Result text.
        content: String,
        /// Wall-clock milliseconds.
        duration_ms: u64,
    },
    /// Running token totals.
    Usage {
        /// Prompt tokens so far.
        input_tokens: u64,
        /// Completion tokens so far.
        output_tokens: u64,
    },
    /// Older messages were replaced by a summary.
    Compacted {
        /// Deterministic compaction id.
        id: String,
        /// How many messages were replaced.
        covered: usize,
        /// Estimated size of the summary.
        summary_tokens: u64,
    },
    /// The run reached a terminal status.
    TurnFinished {
        /// Terminal status.
        status: String,
        /// Final assistant text.
        final_text: String,
        /// Why it stopped.
        reason: UiTurnReason,
    },
    /// The run failed outside the loop's own reporting.
    Error {
        /// Human-readable failure.
        message: String,
    },
    /// A running subagent reported one step (transient, never in the log).
    ///
    /// Only the fields that apply to the event kind are present; a front end
    /// keys on `kind`: `tool_started`, `tool_finished`, `text_delta`, or
    /// `finished`.
    #[serde(rename = "subagent_progress")]
    SubagentProgress {
        /// Runtime name of the child, such as `agent-1`.
        agent: String,
        /// What happened: `tool_started`, `tool_finished`, `text_delta`,
        /// or `finished`.
        kind: String,
        /// Call id shared by a tool start and its result.
        #[serde(skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        /// Tool name for a tool event.
        #[serde(skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        /// Whether a finished tool call failed.
        #[serde(skip_serializing_if = "Option::is_none")]
        ok: Option<bool>,
        /// Appended child text for `text_delta`.
        #[serde(skip_serializing_if = "Option::is_none")]
        delta: Option<String>,
        /// Terminal status for `finished`.
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        /// Final text or failure reason for `finished`.
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

impl TurnEvent {
    /// Project one live subagent progress event into the turn stream.
    ///
    /// Progress is transient: this event is never written to the session log,
    /// which keeps only the child's terminal `task.state`. The fields shared by
    /// all kinds (agent, kind) are always present; the rest depend on `kind`.
    pub fn from_agent_progress(progress: &AgentProgress) -> Self {
        match progress {
            AgentProgress::ToolStarted { agent, call, tool } => Self::SubagentProgress {
                agent: agent.clone(),
                kind: "tool_started".to_string(),
                call_id: Some(call.as_str().to_string()),
                tool: Some(tool.clone()),
                ok: None,
                delta: None,
                status: None,
                reason: None,
            },
            AgentProgress::ToolFinished {
                agent,
                call,
                tool,
                ok,
            } => Self::SubagentProgress {
                agent: agent.clone(),
                kind: "tool_finished".to_string(),
                call_id: Some(call.as_str().to_string()),
                tool: Some(tool.clone()),
                ok: Some(*ok),
                delta: None,
                status: None,
                reason: None,
            },
            AgentProgress::TextDelta { agent, delta } => Self::SubagentProgress {
                agent: agent.clone(),
                kind: "text_delta".to_string(),
                call_id: None,
                tool: None,
                ok: None,
                delta: Some(delta.clone()),
                status: None,
                reason: None,
            },
            AgentProgress::Finished {
                agent,
                status,
                reason,
            } => Self::SubagentProgress {
                agent: agent.clone(),
                kind: "finished".to_string(),
                call_id: None,
                tool: None,
                ok: None,
                delta: None,
                status: Some(status.clone()),
                reason: Some(reason.clone()),
            },
        }
    }
}

/// Turns loop callbacks into events on a channel.
pub struct StreamHooks {
    tx: UnboundedSender<TurnEvent>,
    session_id: String,
    input_tokens: AtomicU64,
    output_tokens: AtomicU64,
    run_id: Mutex<Option<String>>,
}

impl StreamHooks {
    /// Build a stream for one session.
    pub fn new(session_id: impl Into<String>, tx: UnboundedSender<TurnEvent>) -> Self {
        Self {
            tx,
            session_id: session_id.into(),
            input_tokens: AtomicU64::new(0),
            output_tokens: AtomicU64::new(0),
            run_id: Mutex::new(None),
        }
    }

    /// Send one event, ignoring a closed receiver.
    pub fn send(&self, event: TurnEvent) {
        let _ = self.tx.send(event);
    }

    /// Report the terminal state; called by the runner, not the loop.
    pub fn finished(&self, status: RunStatus, text: &str, reason: &TurnReason) {
        self.send(TurnEvent::TurnFinished {
            status: status_name(status).to_string(),
            final_text: text.to_string(),
            reason: UiTurnReason::from_reason(reason),
        });
    }

    /// Report a failure the loop could not turn into a session event.
    pub fn failed(&self, message: impl Into<String>) {
        self.send(TurnEvent::Error {
            message: message.into(),
        });
    }
}

impl RunHooks for StreamHooks {
    fn run_started(&self, run: &RunId) {
        if let Ok(mut slot) = self.run_id.lock() {
            *slot = Some(run.to_string());
        }
        self.send(TurnEvent::TurnStarted {
            session_id: self.session_id.clone(),
            run_id: run.to_string(),
        });
    }

    fn text_delta(&self, delta: &str) {
        if !delta.is_empty() {
            self.send(TurnEvent::TextDelta {
                text: delta.to_string(),
            });
        }
    }

    fn reasoning_delta(&self, delta: &str) {
        if !delta.is_empty() {
            self.send(TurnEvent::ReasoningDelta {
                text: delta.to_string(),
            });
        }
    }

    fn assistant_message(&self, message: &Message) {
        self.send(TurnEvent::AssistantMessage {
            message: UiMessage::from_message(message),
        });
    }

    fn model_call_finished(
        &self,
        _step: u32,
        _duration_ms: u64,
        request: &ContextPlan,
        reply: &ModelReply,
    ) {
        let (input, output) = match reply.usage.as_ref() {
            Some(usage) => (usage.input_tokens, usage.output_tokens),
            None => (request.estimated_tokens, 0),
        };
        let input_tokens = self.input_tokens.fetch_add(input, Ordering::Relaxed) + input;
        let output_tokens = self.output_tokens.fetch_add(output, Ordering::Relaxed) + output;
        self.send(TurnEvent::Usage {
            input_tokens,
            output_tokens,
        });
    }

    fn tool_call_started(&self, call: &CallId, name: &str, arguments: &str) {
        self.send(TurnEvent::ToolCallStarted {
            call_id: call.as_str().to_string(),
            name: name.to_string(),
            arguments: arguments.to_string(),
        });
    }

    fn tool_call_finished(
        &self,
        call: &CallId,
        name: &str,
        _arguments: &str,
        outcome: &ToolOutcome,
        duration_ms: u64,
    ) {
        self.send(TurnEvent::ToolFinished {
            call_id: call.as_str().to_string(),
            name: name.to_string(),
            is_error: outcome.is_error,
            content: outcome.content.clone(),
            duration_ms,
        });
    }

    fn compacted(&self, id: &str, covered: usize, summary_tokens: u64) {
        self.send(TurnEvent::Compacted {
            id: id.to_string(),
            covered,
            summary_tokens,
        });
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
        Role::Developer => "developer",
    }
}

fn abort_by(by: AbortBy) -> &'static str {
    match by {
        AbortBy::User => "user",
        AbortBy::Provider => "provider",
        AbortBy::Disposed => "disposed",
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

/// Seconds since the epoch, for the UI's relative timestamps.
pub fn now_millis() -> i64 {
    now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_core::CallId;

    fn call() -> CallId {
        CallId::parse("call_0123456789abcdef").expect("valid call id")
    }

    #[test]
    fn a_tool_start_serializes_as_subagent_progress() {
        let progress = AgentProgress::ToolStarted {
            agent: "agent-1".to_string(),
            call: call(),
            tool: "read_file".to_string(),
        };
        let json = serde_json::to_string(&TurnEvent::from_agent_progress(&progress))
            .expect("serialize subagent progress");
        assert!(json.contains("\"type\":\"subagent_progress\""), "{json}");
        assert!(json.contains("\"kind\":\"tool_started\""), "{json}");
        assert!(json.contains("\"agent\":\"agent-1\""), "{json}");
        assert!(
            json.contains("\"callId\":\"call_0123456789abcdef\""),
            "{json}"
        );
        assert!(json.contains("\"tool\":\"read_file\""), "{json}");
        eprintln!("subagent_progress sample: {json}");
    }

    #[test]
    fn every_progress_kind_maps_to_its_own_event() {
        let tool_finished = AgentProgress::ToolFinished {
            agent: "agent-1".to_string(),
            call: call(),
            tool: "sleepy".to_string(),
            ok: false,
        };
        let text_delta = AgentProgress::TextDelta {
            agent: "agent-1".to_string(),
            delta: "hello".to_string(),
        };
        let finished = AgentProgress::Finished {
            agent: "agent-1".to_string(),
            status: "completed".to_string(),
            reason: "all done".to_string(),
        };

        let cases = [
            (tool_finished, "tool_finished"),
            (text_delta, "text_delta"),
            (finished, "finished"),
        ];
        for (progress, expected) in cases {
            match TurnEvent::from_agent_progress(&progress) {
                TurnEvent::SubagentProgress { kind, .. } => assert_eq!(kind, expected),
                other => panic!("unexpected event for {expected}: {other:?}"),
            }
        }
    }
}
