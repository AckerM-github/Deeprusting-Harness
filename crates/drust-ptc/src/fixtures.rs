//! 单元测试共用的假工具与调用构造器。

use std::sync::Arc;

use async_trait::async_trait;
use drust_core::CallId;
use drust_llm::ToolCall;
use drust_tools::{Registry, Result, Tool, ToolContext, ToolOutcome};
use serde_json::{json, Value};

/// 回显 text 参数的工具；测试用它验证「程序调工具 → Registry 执行 → 回灌」。
pub(crate) struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "回显 text 参数，供 PTC 桥测试使用。"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": { "type": "string" }
            },
            "required": ["text"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
        match args.get("text").and_then(Value::as_str) {
            Some(text) => Ok(ToolOutcome::ok(text.to_string())),
            None => Ok(ToolOutcome::error("echo requires a string text argument")),
        }
    }
}

/// 只注册了 EchoTool 的注册表。
pub(crate) fn echo_registry() -> Registry {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(EchoTool))
        .expect("register echo tool");
    registry
}

/// 构造一次工具调用；参数会被序列化成 ToolCall.arguments 里的原始 JSON。
pub(crate) fn tool_call(name: &str, arguments: Value) -> (CallId, ToolCall) {
    let call_id = CallId::new();
    let arguments = serde_json::to_string(&arguments).expect("serialize tool arguments");
    let id = call_id.as_str().to_string();
    (
        call_id,
        ToolCall {
            id,
            name: name.to_string(),
            arguments,
        },
    )
}
