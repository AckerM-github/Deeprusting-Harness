//! `ask_user_question`: let the model stop and ask a human.
//!
//! The tool itself has no I/O: it only declares the shape of a question. The
//! loop sees `Tool::asks_user()`, writes `question.requested`, waits through the
//! `QuestionAsker` seam, writes `question.answered`, and turns the answer into
//! this call's tool result. A tool that is never executed must not pretend it
//! can answer, so `call` fails loudly if the loop ever routes it here.

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// The question tool.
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
        false
    }

    fn asks_user(&self) -> bool {
        true
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
        Err(ToolError::InvalidArgs(
            "ask_user_question is resolved by the agent loop, not executed as a tool".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schema_is_closed_and_asks_for_a_question() {
        let schema = AskUserQuestion.schema();
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(schema["required"], json!(["question"]));
        assert_eq!(schema["properties"]["options"]["maxItems"], json!(8));
    }

    #[test]
    fn the_loop_owns_this_tool() {
        assert!(AskUserQuestion.asks_user());
        assert!(!AskUserQuestion.parallel_safe());
        assert!(!AskUserQuestion.requires_approval(&json!({})));
    }
}
