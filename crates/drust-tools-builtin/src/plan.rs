//! `exit_plan_mode`: the plan is written; leave plan mode and allow execution.
//!
//! The tool does no I/O of its own. It returns a `plan.mode` effect that tells
//! the loop to record the switch from planning to execution.

use serde_json::{json, Value};

use drust_tools::{Result, Tool, ToolContext, ToolOutcome};

/// Leave plan mode once the plan is ready.
pub struct ExitPlanMode;

#[async_trait::async_trait]
impl Tool for ExitPlanMode {
    fn name(&self) -> &str {
        "exit_plan_mode"
    }

    fn description(&self) -> &str {
        "计划已经写好，退出计划模式，允许执行。"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
        Ok(ToolOutcome::ok(
            "plan mode exited; proceed with execution unless the user asks for more planning",
        )
        .with_effect("plan.mode", json!({"mode": "execute"})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_tools::ToolEffect;

    #[tokio::test]
    async fn exits_plan_mode_and_reports_the_switch() {
        let out = ExitPlanMode
            .call(json!({}), &ToolContext::new("."))
            .await
            .unwrap();

        assert!(!out.is_error, "{}", out.content);
        assert_eq!(
            out.content,
            "plan mode exited; proceed with execution unless the user asks for more planning"
        );
        assert_eq!(
            out.effects,
            vec![ToolEffect::new("plan.mode", json!({"mode": "execute"}))]
        );
        assert!(!ExitPlanMode.parallel_safe());
    }
}
