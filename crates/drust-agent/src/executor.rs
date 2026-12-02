//! The execution seam: how one step's tool calls become finished runs.
//!
//! The loop decides which calls may run (approval) and records every result in
//! the log. How the allowed calls are grouped, overlapped, and cut short when
//! the turn is cancelled lives behind ToolExecutor, so a host can replace that
//! policy without touching the loop.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use drust_core::CallId;
use drust_llm::ToolCall;
use drust_tools::{Registry, ToolContext, ToolError, ToolOutcome};

use crate::hooks::{notify, NoopHooks, RunHooks};

/// One finished tool execution: what came back, why it failed, and how long it
/// took. Bundled so a batch result stays readable.
///
/// Public because ToolExecutor::execute returns it: a trait other crates may
/// implement cannot expose a crate-private type in its signature.
#[derive(Clone, Debug)]
pub struct ToolRun {
    /// What the tool produced, exactly as the model will read it.
    pub outcome: ToolOutcome,
    /// Stable machine-readable failure code, when the call failed.
    pub error_code: Option<String>,
    /// Wall-clock time the call took, excluding observers.
    pub duration_ms: u64,
}

/// Runs one step's already-announced calls.
///
/// Calls are in the order the model gave them and are already recorded as
/// tool.call; the returned vector has the same length and order. A None slot
/// means the call was cancelled before it started, so it gets no result.
#[async_trait::async_trait]
pub trait ToolExecutor: Send + Sync {
    /// Execute the batch, returning one slot per call.
    async fn execute(
        &self,
        calls: &[(CallId, ToolCall)],
        ctx: &ToolContext,
        cancel: &Arc<AtomicBool>,
    ) -> Vec<Option<ToolRun>>;
}

/// The default executor: a registry, run in batches by parallel-safety.
///
/// Consecutive parallel-safe calls overlap; a call that is not parallel-safe
/// gets a batch to itself, so it never runs alongside anything else. The
/// cancellation flag is checked between batches, never in the middle of one.
pub struct NativeExecutor {
    tools: Registry,
    hooks: Arc<dyn RunHooks>,
}

impl NativeExecutor {
    /// An executor over the registry with no observers attached.
    pub fn new(tools: Registry) -> Self {
        Self {
            tools,
            hooks: Arc::new(NoopHooks),
        }
    }

    /// Attach the observer told about each call as it starts and finishes.
    ///
    /// The AgentLoop default executor receives the loop's own hooks this way;
    /// standalone users may leave it at the no-op default.
    pub fn with_hooks(mut self, hooks: Arc<dyn RunHooks>) -> Self {
        self.hooks = hooks;
        self
    }
}

#[async_trait::async_trait]
impl ToolExecutor for NativeExecutor {
    async fn execute(
        &self,
        calls: &[(CallId, ToolCall)],
        ctx: &ToolContext,
        cancel: &Arc<AtomicBool>,
    ) -> Vec<Option<ToolRun>> {
        let mut outcomes: Vec<Option<ToolRun>> = calls.iter().map(|_| None).collect();
        let mut index = 0;
        while index < calls.len() {
            if cancel.load(Ordering::SeqCst) {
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
                    // Every call sees the loop's cancellation flag even when the
                    // shared context was built by another caller.
                    let mut call_ctx =
                        ToolContext::with_cancel_flag(ctx.cwd().to_path_buf(), Arc::clone(cancel));
                    if let Some(sandbox) = ctx.sandbox() {
                        call_ctx = call_ctx.with_sandbox(sandbox);
                    }
                    let name = call.name.clone();
                    let arguments = call.arguments.clone();
                    let call_id = call_id.clone();
                    let tools = &self.tools;
                    let hooks = Arc::clone(&self.hooks);
                    async move {
                        notify(|| hooks.tool_call_started(&call_id, &name, &arguments));
                        let started = Instant::now();
                        let (outcome, error_code) =
                            run_tool(tools, &name, &arguments, &call_ctx).await;
                        ToolRun {
                            outcome,
                            error_code,
                            duration_ms: started.elapsed().as_millis() as u64,
                        }
                    }
                })
                .collect();
            let batch = futures::future::join_all(futures).await;
            // Report finishes in model order, not completion order, so a
            // parallel batch stays deterministic for observers.
            for (offset, run) in batch.into_iter().enumerate() {
                let (call_id, call) = &calls[index + offset];
                notify(|| {
                    self.hooks.tool_call_finished(
                        call_id,
                        &call.name,
                        &call.arguments,
                        &run.outcome,
                        run.duration_ms,
                    )
                });
                outcomes[index + offset] = Some(run);
            }
            index = end;
        }
        outcomes
    }
}

/// Run one tool, turning every failure into a result the model can read.
async fn run_tool(
    tools: &Registry,
    name: &str,
    arguments: &str,
    ctx: &ToolContext,
) -> (ToolOutcome, Option<String>) {
    let args: serde_json::Value = match serde_json::from_str(arguments) {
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
