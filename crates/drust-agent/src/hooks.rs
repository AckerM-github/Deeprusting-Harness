//! Observers for the loop. Every method has a no-op default, and the loop
//! suppresses panics from them so a broken sink cannot break a run.

use drust_core::{CallId, Message, RunId};
use drust_llm::ModelReply;
use drust_session::RunStatus;
use drust_tools::ToolOutcome;

use crate::approval::ApprovalRequest;
use crate::context::ContextPlan;

/// Streaming and lifecycle callbacks.
pub trait RunHooks: Send + Sync {
    /// A run began.
    fn run_started(&self, _run: &RunId) {}
    /// A step began; `step` is the zero-based index.
    fn step_started(&self, _step: u32) {}
    /// A text delta arrived from the provider.
    fn text_delta(&self, _delta: &str) {}
    /// A reasoning delta arrived from the provider.
    fn reasoning_delta(&self, _delta: &str) {}
    /// The assistant message for one step was committed.
    fn assistant_message(&self, _message: &Message) {}
    /// One model call returned, with what the provider billed and how long it
    /// took. Observers use this for traces; it is never written to the log.
    fn model_call_finished(
        &self,
        _step: u32,
        _duration_ms: u64,
        _request: &ContextPlan,
        _reply: &ModelReply,
    ) {
    }
    /// A tool call is about to run, with the raw argument JSON.
    fn tool_call_started(&self, _call: &CallId, _name: &str, _arguments: &str) {}
    /// A tool call finished, with its wall-clock duration.
    fn tool_call_finished(
        &self,
        _call: &CallId,
        _name: &str,
        _arguments: &str,
        _outcome: &ToolOutcome,
        _duration_ms: u64,
    ) {
    }
    /// A tool call is waiting for an approval decision.
    fn approval_requested(&self, _request: &ApprovalRequest) {}
    /// A compaction summary replaced a block of older messages.
    ///
    /// `id` is the deterministic compaction id, `covered` is how many messages
    /// the summary replaced, and `summary_tokens` is the estimated size of the
    /// summary that now stands in their place.
    fn compacted(&self, _id: &str, _covered: usize, _summary_tokens: u64) {}
    /// The run reached a terminal status.
    fn run_finished(&self, _status: RunStatus, _text: &str) {}
}

/// Discards every callback.
pub struct NoopHooks;

impl RunHooks for NoopHooks {}

/// Never let an observer break a run: a panicking callback is swallowed.
pub(crate) fn notify(action: impl FnOnce()) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(action));
}
