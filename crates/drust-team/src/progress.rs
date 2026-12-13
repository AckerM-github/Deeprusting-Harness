//! Live progress of a running subagent.
//!
//! A background child started by [`TeamRuntime`](crate::TeamRuntime) runs in its
//! own session, so a parent cannot read the child's log while the run is still
//! going. This module carries what the child is doing across instead: every
//! agent owns one broadcast channel of [`AgentProgress`] events, fed by
//! [`ProgressHooks`] from the child loop's own hook callbacks.
//!
//! Progress is transient by design. Nothing here is written to a session log;
//! the log keeps only the durable record (the terminal `task.state`). A receiver
//! that falls behind loses events and counts them, so watching a child can never
//! slow it down.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use drust_agent::RunHooks;
use drust_core::CallId;
use drust_session::RunStatus;
use drust_tools::ToolOutcome;
use tokio::sync::broadcast;

/// How many progress events one child buffers for a slow receiver.
pub const PROGRESS_CAPACITY: usize = 128;

/// How much child text a `Finished` reason keeps.
const REASON_LIMIT: usize = 200;

/// One observable step of a running subagent.
///
/// Every variant names the agent it belongs to, because a parent may watch
/// several children at once. The events are cheap to clone and are meant to be
/// shown or serialized by whoever receives them; this crate does not pick an
/// encoding.
#[derive(Debug, Clone)]
pub enum AgentProgress {
    /// A tool call is about to run.
    ToolStarted {
        /// Name of the agent that issued the call.
        agent: String,
        /// Id shared by the tool call and its result.
        call: CallId,
        /// Tool name.
        tool: String,
    },
    /// A tool call finished.
    ToolFinished {
        /// Name of the agent that issued the call.
        agent: String,
        /// Id shared by the tool call and its result.
        call: CallId,
        /// Tool name.
        tool: String,
        /// False when the tool itself reported an error.
        ok: bool,
    },
    /// A fragment of assistant text arrived.
    TextDelta {
        /// Name of the agent that produced the text.
        agent: String,
        /// The fragment exactly as the provider streamed it.
        delta: String,
    },
    /// The child's run reached a terminal state.
    ///
    /// A normal completed run yields exactly one event. A run whose status the
    /// runtime adjusted after the last turn (a child cancelled while it waited
    /// for a follow-up message) may yield a second, corrective one.
    Finished {
        /// Name of the agent that finished.
        agent: String,
        /// One of `completed`, `failed`, or `cancelled`.
        status: String,
        /// Final text, or the failure reason when there is no text.
        reason: String,
    },
}

/// Sending half of one agent's progress channel.
pub type ProgressTx = broadcast::Sender<AgentProgress>;

/// Channel and terminal status of one agent, shared by its hooks and handles.
///
/// The runtime creates one per spawned child; every [`crate::AgentHandle`]
/// snapshot clones the same `Arc`, so a parent may subscribe from the handle
/// returned by `list` or `wait` instead of the one it had right after spawning.
#[derive(Debug)]
pub struct ProgressState {
    /// Runtime-assigned agent name attached to every event.
    agent: String,
    /// Broadcast side; a send with no receivers is ignored.
    tx: ProgressTx,
    /// How many events were actually published to at least one receiver.
    emitted: AtomicU64,
    /// Counter shared with receivers so drops are counted in one place.
    lagged: Arc<AtomicU64>,
    /// Terminal status already reported, used to avoid a duplicate.
    last_finished: Mutex<Option<String>>,
}

impl ProgressState {
    /// Create the progress state of one agent with the default capacity.
    pub fn new(agent: impl Into<String>) -> Self {
        Self::with_capacity(agent, PROGRESS_CAPACITY)
    }

    /// Create the progress state of one agent with an explicit buffer size.
    pub fn with_capacity(agent: impl Into<String>, capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(1));
        Self {
            agent: agent.into(),
            tx,
            emitted: AtomicU64::new(0),
            lagged: Arc::new(AtomicU64::new(0)),
            last_finished: Mutex::new(None),
        }
    }

    /// The sending half of this agent's channel.
    pub fn tx(&self) -> ProgressTx {
        self.tx.clone()
    }

    /// Subscribe a receiver that counts the events it misses.
    pub fn subscribe(&self) -> ProgressReceiver {
        ProgressReceiver {
            rx: self.tx.subscribe(),
            lagged: Arc::clone(&self.lagged),
        }
    }

    /// Events dropped by receivers that fell behind so far.
    pub fn lagged(&self) -> u64 {
        self.lagged.load(Ordering::Relaxed)
    }

    /// Events this state published to at least one receiver.
    ///
    /// A send that reaches no receiver is not published and is not counted, so
    /// this is the number of events a watching parent could have observed.
    pub fn emitted(&self) -> u64 {
        self.emitted.load(Ordering::Relaxed)
    }

    /// The name every event from this state carries.
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// Publish one event, ignoring a channel that has no listener.
    fn emit(&self, progress: AgentProgress) {
        if self.tx.send(progress).is_ok() {
            self.emitted.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Publish the terminal event and remember its status.
    pub(crate) fn finish(&self, status: &str, reason: String) {
        {
            let mut last = self
                .last_finished
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *last = Some(status.to_string());
        }
        self.emit(AgentProgress::Finished {
            agent: self.agent.clone(),
            status: status.to_string(),
            reason,
        });
    }

    /// Publish the terminal event unless the child's own hooks already did.
    ///
    /// The hooks report the status of the last turn; the runtime knows the
    /// status of the whole child run, which differs when a cancellation
    /// adjusted it. This keeps the common completed case at one event.
    pub(crate) fn finish_if_changed(&self, status: &str, reason: String) {
        let reported = {
            let last = self
                .last_finished
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            last.as_deref() == Some(status)
        };
        if !reported {
            self.finish(status, reason);
        }
    }
}

/// The receiving half of one agent's progress channel.
#[derive(Debug)]
pub struct ProgressReceiver {
    rx: broadcast::Receiver<AgentProgress>,
    /// Counter shared with the sending state: drops are visible from handles too.
    lagged: Arc<AtomicU64>,
}

impl ProgressReceiver {
    /// Wait for the next event.
    ///
    /// `None` means the child's channel is gone and no further event will ever
    /// arrive. Events the receiver fell behind on are dropped and counted, never
    /// buffered up into the child's run.
    pub async fn recv(&mut self) -> Option<AgentProgress> {
        loop {
            match self.rx.recv().await {
                Ok(event) => return Some(event),
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    self.lagged.fetch_add(missed, Ordering::Relaxed);
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    /// Take the next buffered event without waiting.
    pub fn try_recv(&mut self) -> Option<AgentProgress> {
        loop {
            match self.rx.try_recv() {
                Ok(event) => return Some(event),
                Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                    self.lagged.fetch_add(missed, Ordering::Relaxed);
                }
                Err(broadcast::error::TryRecvError::Empty)
                | Err(broadcast::error::TryRecvError::Closed) => return None,
            }
        }
    }

    /// Events this receiver dropped because it could not keep up.
    pub fn lagged(&self) -> u64 {
        self.lagged.load(Ordering::Relaxed)
    }
}

/// Forwards a child loop's hook callbacks into its agent's progress channel.
///
/// Only the callbacks a parent can act on are forwarded: tool calls, streamed
/// text, and the terminal status. The rest stay with the sinks the child already
/// has, because this one is fanned out next to them: adding progress never
/// changes what existing telemetry sees.
pub struct ProgressHooks {
    state: Arc<ProgressState>,
}

impl ProgressHooks {
    /// Wrap one agent's progress state.
    pub fn new(state: Arc<ProgressState>) -> Self {
        Self { state }
    }
}

impl RunHooks for ProgressHooks {
    fn text_delta(&self, delta: &str) {
        self.state.emit(AgentProgress::TextDelta {
            agent: self.state.agent.clone(),
            delta: delta.to_string(),
        });
    }

    fn tool_call_started(&self, call: &CallId, name: &str, _arguments: &str) {
        self.state.emit(AgentProgress::ToolStarted {
            agent: self.state.agent.clone(),
            call: call.clone(),
            tool: name.to_string(),
        });
    }

    fn tool_call_finished(
        &self,
        call: &CallId,
        name: &str,
        _arguments: &str,
        outcome: &ToolOutcome,
        _duration_ms: u64,
    ) {
        self.state.emit(AgentProgress::ToolFinished {
            agent: self.state.agent.clone(),
            call: call.clone(),
            tool: name.to_string(),
            ok: !outcome.is_error,
        });
    }

    fn run_finished(&self, status: RunStatus, text: &str) {
        let status = status_name(status);
        self.state.finish(status, finish_reason(status, text));
    }
}

/// The wire name of a run status, matching the `task.state` vocabulary.
pub(crate) fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

/// A short, single-line reason for an [`AgentProgress::Finished`] event.
pub(crate) fn finish_reason(status: &str, text: &str) -> String {
    let reason: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(REASON_LIMIT)
        .collect();
    if reason.is_empty() {
        status.to_string()
    } else {
        reason
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deltas(state: &ProgressState, count: usize) {
        for index in 0..count {
            state.emit(AgentProgress::TextDelta {
                agent: state.agent().to_string(),
                delta: format!("chunk-{index}"),
            });
        }
    }

    #[test]
    fn a_small_buffer_drops_and_counts_events() {
        let state = ProgressState::with_capacity("agent-1", 2);
        let mut receiver = state.subscribe();
        deltas(&state, 5);

        let mut received = 0;
        while receiver.try_recv().is_some() {
            received += 1;
        }
        assert_eq!(
            received, 2,
            "a capacity-2 channel retains its newest events"
        );
        assert!(receiver.lagged() >= 1, "dropped events are counted");
        assert_eq!(
            state.lagged(),
            receiver.lagged(),
            "one counter for the agent"
        );
    }

    #[test]
    fn sending_without_a_receiver_is_ignored() {
        let state = ProgressState::new("agent-1");
        // No receiver: every send fails, and the failure is dropped quietly.
        deltas(&state, 1_000);
        assert_eq!(state.lagged(), 0);

        let mut receiver = state.subscribe();
        deltas(&state, 1);
        assert!(matches!(
            receiver.try_recv(),
            Some(AgentProgress::TextDelta { .. })
        ));
    }

    #[test]
    fn only_published_events_are_counted() {
        let state = ProgressState::with_capacity("agent-1", 8);
        deltas(&state, 3);
        assert_eq!(
            state.emitted(),
            0,
            "a send without a receiver is not published"
        );

        let mut receiver = state.subscribe();
        deltas(&state, 2);
        assert_eq!(state.emitted(), 2);
        while receiver.try_recv().is_some() {}
    }

    #[test]
    fn finish_is_reported_once_per_status() {
        let state = ProgressState::with_capacity("agent-1", 8);
        let mut receiver = state.subscribe();
        state.finish("completed", "done".to_string());
        state.finish_if_changed("completed", "done again".to_string());
        state.finish_if_changed("cancelled", "stopped".to_string());

        let mut statuses = Vec::new();
        while let Some(AgentProgress::Finished { status, .. }) = receiver.try_recv() {
            statuses.push(status);
        }
        assert_eq!(statuses, ["completed", "cancelled"]);
    }

    #[test]
    fn a_reason_falls_back_to_the_status() {
        assert_eq!(finish_reason("failed", "   "), "failed");
        assert_eq!(finish_reason("completed", " all done "), "all done");
    }
}
