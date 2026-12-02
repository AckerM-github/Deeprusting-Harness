//! The model-facing view of delegation.

use std::sync::Arc;

use serde_json::{json, Value};

use drust_agent::BudgetLimits;
use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

use crate::{ParentInfo, SubagentHost, SubagentSpec};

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

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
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

        let (session_id, result) = self.host.spawn(&self.parent, spec).await;
        match result {
            Ok(outcome) => {
                let text = if outcome.text.is_empty() {
                    "(the subagent produced no text)".to_string()
                } else {
                    outcome.text
                };
                Ok(ToolOutcome::ok(text))
            }
            Err(err) => {
                let content = match session_id {
                    Some(id) => format!("subagent failed (session {id}): {err}"),
                    None => format!("subagent failed: {err}"),
                };
                Ok(ToolOutcome::error(content))
            }
        }
    }
}
