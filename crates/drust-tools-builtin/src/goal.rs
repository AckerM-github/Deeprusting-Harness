//! `goal`: declare the session goal the agent loop maintains.
//!
//! The tool never reads or writes goal state: resolving `set`/`pause`/`resume`/
//! `clear` needs the current session goal, which only the loop holds. So `call`
//! always fails; the loop is expected to intercept this tool by name.

use serde_json::{json, Value};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// Action names the loop understands.
const ACTIONS: [&str; 4] = ["set", "pause", "resume", "clear"];

/// Declare a goal for the session.
pub struct Goal;

#[async_trait::async_trait]
impl Tool for Goal {
    fn name(&self) -> &str {
        "goal"
    }

    fn description(&self) -> &str {
        "维护当前会话的目标：set 需要 objective；pause/resume/clear 不需要参数；目标由循环维护，工具本身不写状态。"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ACTIONS
                },
                "objective": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 2000
                },
                "max_rounds": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 32
                }
            },
            "required": ["action"],
            "additionalProperties": false
        })
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
        Err(ToolError::InvalidArgs(
            "the goal tool is resolved by the agent loop, not executed as a tool".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schema_requires_an_action_and_closes_the_object() {
        let schema = Goal.schema();
        assert_eq!(schema["type"], json!("object"));
        assert_eq!(schema["required"], json!(["action"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(schema["properties"]["action"]["enum"], json!(ACTIONS));
        assert_eq!(schema["properties"]["objective"]["minLength"], json!(1));
        assert_eq!(schema["properties"]["objective"]["maxLength"], json!(2000));
        assert_eq!(schema["properties"]["max_rounds"]["minimum"], json!(1));
        assert_eq!(schema["properties"]["max_rounds"]["maximum"], json!(32));
    }

    #[tokio::test]
    async fn the_loop_resolves_this_tool_not_a_call() {
        let out = Goal
            .call(json!({"action": "set"}), &ToolContext::new("."))
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
        assert!(!Goal.parallel_safe());
    }
}
