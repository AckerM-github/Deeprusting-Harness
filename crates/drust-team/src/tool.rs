//! The model-facing view of delegation.

use std::sync::Arc;

use serde_json::{json, Value};

use drust_agent::BudgetLimits;
use drust_session::RunStatus;
use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

use crate::{ParentInfo, SubagentHost, SubagentSpec, TeamError};

/// The `subagent` tool: run one child agent and return only its final text.
///
/// Instances are bound to the parent that registered them, so the child log
/// always records the right `parent_id` and depth.
pub struct SubagentTool {
    host: Arc<SubagentHost>,
    parent: ParentInfo,
}

impl SubagentTool {
    /// Bind the tool to a host and the parent that is calling it.
    pub(crate) fn new(host: Arc<SubagentHost>, parent: ParentInfo) -> Self {
        Self { host, parent }
    }
}

/// The `task.state` status a finished child run reports.
fn task_status(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

/// Collapse whitespace and keep at most `limit` characters.
///
/// Returns `None` for text that is blank after collapsing.
fn summarize(text: &str, limit: usize) -> Option<String> {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(collapsed.chars().take(limit).collect())
}

/// Build the `task.state` effect the runner turns into a `task.state` event.
fn task_state_effect(task_id: &str, status: &str, title: String, detail: Option<String>) -> Value {
    json!({
        "task_id": task_id,
        "status": status,
        "title": title,
        "detail": detail,
    })
}

#[async_trait::async_trait]
impl Tool for SubagentTool {
    fn name(&self) -> &str {
        "subagent"
    }

    fn description(&self) -> &str {
        "Delegate a self-contained task to a fresh subagent. The subagent runs in \
         its own session with its own context window and returns only its final \
         text, so use it to explore questions without polluting this conversation."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string"},
                "system": {"type": "string"}
            },
            "required": ["prompt"]
        })
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|prompt| !prompt.trim().is_empty())
            .ok_or_else(|| {
                ToolError::InvalidArgs("prompt is required and must not be blank".to_string())
            })?;
        let system = args
            .get("system")
            .and_then(Value::as_str)
            .map(str::to_string);
        let spec = SubagentSpec {
            prompt: prompt.to_string(),
            system,
            model: None,
            limits: BudgetLimits::default(),
        };

        // The child shares the parent turn's cancel flag, so stopping the
        // turn stops the delegation instead of leaving it running.
        let (session_id, result) = self
            .host
            .spawn_cancellable(&self.parent, spec, Some(ctx.cancel_flag()))
            .await;
        let title = summarize(prompt, 40).unwrap_or_default();
        match result {
            Ok(outcome) => {
                // Only the terminal state is visible here: the tool call is a
                // single round trip, so there is no separate "started" effect.
                let task_id = session_id
                    .as_ref()
                    .map(|id| id.as_str().to_string())
                    .unwrap_or_else(|| outcome.session_id.as_str().to_string());
                let effect = task_state_effect(
                    &task_id,
                    task_status(outcome.status),
                    title,
                    summarize(&outcome.text, 200),
                );
                let text = if outcome.text.is_empty() {
                    "(the subagent produced no text)".to_string()
                } else {
                    outcome.text
                };
                Ok(ToolOutcome::ok(text).with_effect("task.state", effect))
            }
            Err(err) => {
                if matches!(err, TeamError::Cancelled) {
                    let (content, status) = match &session_id {
                        Some(id) => (format!("subagent cancelled (session {id})"), "cancelled"),
                        None => (
                            "subagent cancelled with the parent turn".to_string(),
                            "cancelled",
                        ),
                    };
                    return Ok(match &session_id {
                        Some(id) => ToolOutcome::error(content).with_effect(
                            "task.state",
                            task_state_effect(id.as_str(), status, title, None),
                        ),
                        None => ToolOutcome::error(content),
                    });
                }
                let content = match &session_id {
                    Some(id) => format!("subagent failed (session {id}): {err}"),
                    None => format!("subagent failed: {err}"),
                };
                let outcome = ToolOutcome::error(content);
                // A child session was created, so the task panel can show the
                // failure; a spawn that never started has no task to report.
                match &session_id {
                    Some(id) => Ok(outcome.with_effect(
                        "task.state",
                        task_state_effect(
                            id.as_str(),
                            "failed",
                            title,
                            summarize(&err.to_string(), 200),
                        ),
                    )),
                    None => Ok(outcome),
                }
            }
        }
    }
}
