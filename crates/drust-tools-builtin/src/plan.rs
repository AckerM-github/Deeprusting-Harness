//! `exit_plan_mode`：计划已写好，退出计划模式、允许执行。
//!
//! 工具自身不做任何 IO，只返回一条 `plan.mode` 副作用，由 loop 记录
//! “从规划切到执行”这个状态变化。
//! 关键不变量：不可并发执行（切换模式是全 turn 级的状态）。

use serde_json::{json, Value};

use drust_tools::{Result, Tool, ToolContext, ToolOutcome};

/// 计划就绪后退出计划模式。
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
        // 模式切换必须串行：并发调用会与同批次里的其他调用互相矛盾。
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

    // 调用应返回执行模式提示，并携带唯一的 plan.mode 副作用。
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
