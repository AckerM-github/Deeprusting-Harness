//! `ask_user_question`：让模型停下来问人。
//!
//! 工具自身没有任何 IO，只声明问题的形状。loop 看到 `Tool::asks_user()` 后
//! 自己写 `question.requested`、经 `QuestionAsker` 接缝等待、写
//! `question.answered`，再把答案变成本次调用的工具结果。
//! 因此 `call` 若真被执行说明路由出错，必须显式失败而不是假装能回答。

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// 提问工具（只声明形状，实际由 loop 处理）。
#[derive(Debug, Default, Clone, Copy)]
pub struct AskUserQuestion;

#[async_trait]
impl Tool for AskUserQuestion {
    fn name(&self) -> &str {
        "ask_user_question"
    }

    fn description(&self) -> &str {
        "Ask the user a question and wait for the answer. Use it when a decision, a \
         missing fact, or a preference blocks progress; do not guess. Options are a \
         hint, not a cage: the user may answer freely unless allow_custom is false."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "question": {
                    "type": "string",
                    "description": "The question, in one or two sentences.",
                    "minLength": 1
                },
                "options": {
                    "type": "array",
                    "description": "Suggested answers the user may pick from.",
                    "items": { "type": "string" },
                    "maxItems": 8
                },
                "allow_custom": {
                    "type": "boolean",
                    "description": "Whether a free-form answer is accepted. Defaults to true."
                }
            },
            "required": ["question"],
            "additionalProperties": false
        })
    }

    fn parallel_safe(&self) -> bool {
        // 提问必须独占：同一批次里并发问多个问题没有语义。
        false
    }

    fn asks_user(&self) -> bool {
        true
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
        // 防御性失败：执行到这里说明 loop 没有按 asks_user 分流，属于内部错误。
        Err(ToolError::InvalidArgs(
            "ask_user_question is resolved by the agent loop, not executed as a tool".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // schema 必须是封闭对象，且只强制要求 question。
    #[test]
    fn the_schema_is_closed_and_asks_for_a_question() {
        let schema = AskUserQuestion.schema();
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(schema["required"], json!(["question"]));
        assert_eq!(schema["properties"]["options"]["maxItems"], json!(8));
    }

    // asks_user / parallel_safe / requires_approval 的组合必须让 loop 接管。
    #[test]
    fn the_loop_owns_this_tool() {
        assert!(AskUserQuestion.asks_user());
        assert!(!AskUserQuestion.parallel_safe());
        assert!(!AskUserQuestion.requires_approval(&json!({})));
    }
}
