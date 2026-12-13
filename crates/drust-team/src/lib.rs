//! Subagents: same-process delegation into an independent session.
//!
//! A subagent is not a thread and not a tool call in disguise. It is a full
//! child session with its own log, its own context window, and its own run of
//! the agent loop. Only a final text crosses back to the caller, so exploring a
//! question cannot pollute the caller's transcript.
//!
//! [`SubagentHost`] owns what every child shares: the provider, the model, the
//! tool set, and the directory session logs live in. [`SubagentHost::tool`]
//! exposes the same capability to a model as the `subagent` tool, and
//! [`run_all`] fans several specs out concurrently.
//!
//! [`TeamRuntime`] is the background counterpart: spawning returns at once with
//! a name, and later calls list, wait for, message, or interrupt the children
//! by name.

mod error;
mod host;
mod progress;
mod runtime;
mod team_tool;
mod tool;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use drust_agent::BudgetLimits;
use drust_core::{RunId, SessionId};
use drust_session::RunStatus;

pub use error::{Result, TeamError};
pub use host::{HooksFactory, SubagentHost};
pub use progress::{
    AgentProgress, ProgressHooks, ProgressReceiver, ProgressState, ProgressTx, PROGRESS_CAPACITY,
};
pub use runtime::{AgentHandle, SpawnedAgent, TeamRuntime, ToolKind};
pub use team_tool::TeamTool;
pub use tool::SubagentTool;

/// Where a subagent sits in the delegation tree, as seen by the caller.
#[derive(Debug, Clone)]
pub struct ParentInfo {
    /// Session id of the caller; recorded as the child's `parent_id`.
    pub session_id: SessionId,
    /// How deep the caller already is; a child runs at `depth + 1`.
    pub depth: u32,
    /// Working directory the child inherits.
    pub cwd: PathBuf,
}

/// One request to spawn a subagent.
#[derive(Debug, Clone, Default)]
pub struct SubagentSpec {
    /// The user prompt that starts the child run.
    pub prompt: String,
    /// Optional system prompt; the child inherits nothing else from the parent.
    pub system: Option<String>,
    /// Model id override; `None` uses the host's model.
    pub model: Option<String>,
    /// Budget caps for the child run.
    pub limits: BudgetLimits,
}

/// What a finished subagent returns to its caller.
///
/// Only this text crosses back into the parent context; the child's full
/// transcript stays in the child's own log.
#[derive(Debug, Clone)]
pub struct SubagentOutcome {
    /// Session id of the child log.
    pub session_id: SessionId,
    /// Run id inside the child session.
    pub run_id: RunId,
    /// Terminal status of the child run.
    pub status: RunStatus,
    /// Last assistant text of the child run.
    pub text: String,
    /// Model calls the child made.
    pub steps: u32,
    /// Tool calls the child executed.
    pub tool_calls: u32,
    /// Prompt tokens the child spent.
    pub input_tokens: u64,
    /// Completion tokens the child spent.
    pub output_tokens: u64,
}

/// Run several specs concurrently against the same host.
///
/// Every spec gets its own session, so the results are independent. Order of
/// the returned vector matches the order of `specs`; a failure in one spec
/// does not stop the others.
pub async fn run_all(
    host: &Arc<SubagentHost>,
    parent: &ParentInfo,
    specs: Vec<SubagentSpec>,
) -> Vec<Result<SubagentOutcome>> {
    let tasks = specs.into_iter().map(|spec| {
        let host = Arc::clone(host);
        let parent = parent.clone();
        async move { host.run(&parent, spec).await }
    });
    futures::future::join_all(tasks).await
}

/// Run several specs concurrently, never more than `max_concurrency` at once.
///
/// Order of the returned vector matches the order of `specs`; a failure in one
/// spec does not stop the others. Once `cancel` flips, queued specs are refused
/// and children that are already running are stopped.
pub async fn run_all_with_limit(
    host: &Arc<SubagentHost>,
    parent: &ParentInfo,
    specs: Vec<SubagentSpec>,
    max_concurrency: usize,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<Result<SubagentOutcome>> {
    let semaphore = Arc::new(tokio::sync::Semaphore::new(max_concurrency.max(1)));
    let tasks = specs.into_iter().map(|spec| {
        let host = Arc::clone(host);
        let parent = parent.clone();
        let cancel = cancel.clone();
        let semaphore = Arc::clone(&semaphore);
        async move {
            let _permit = match semaphore.acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => return Err(TeamError::Cancelled),
            };
            if let Some(flag) = &cancel {
                if flag.load(Ordering::SeqCst) {
                    return Err(TeamError::Cancelled);
                }
            }
            host.run_cancellable(&parent, spec, cancel).await
        }
    });
    futures::future::join_all(tasks).await
}
