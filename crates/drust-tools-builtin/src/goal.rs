//! `goal`：声明 agent loop 维护的会话目标。
//!
//! 工具从不读写 goal 状态：解析 `set`/`pause`/`resume`/`clear` 需要当前目标，
//! 而目标只存在 loop 里。因此 `call` 永远失败，loop 必须按工具名拦截它。
//! 关键不变量：工具只声明参数形状，不落任何状态。

use serde_json::{json, Value};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// loop 能理解的动作名；与 schema 的 `enum` 同源。
const ACTIONS: [&str; 4] = ["set", "pause", "resume", "clear"];

/// 声明/暂停/恢复/清除会话目标的工具（实际由 loop 处理）。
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
        // 目标状态是单值，并发修改没有意义且不可判定顺序。
        false
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
        // 防御性失败：执行到这里说明 loop 没有按名字拦截，属于接线错误。
        Err(ToolError::InvalidArgs(
            "the goal tool is resolved by the agent loop, not executed as a tool".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // schema 只要求 action，并封闭对象、限定各字段范围。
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

    // 直接调用必须失败，证明状态只能由 loop 维护。
    #[tokio::test]
    async fn the_loop_resolves_this_tool_not_a_call() {
        let out = Goal
            .call(json!({"action": "set"}), &ToolContext::new("."))
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
        assert!(!Goal.parallel_safe());
    }
}
