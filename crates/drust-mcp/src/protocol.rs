//! MCP 在 stdio 上定义的 JSON-RPC 2.0 消息与载荷形状。
//!
//! MCP 按行分隔：一行一个 JSON 对象，分别是请求、响应或通知。本模块只负责构造
//! 出站消息、解码入站消息；分帧与 id 匹配在 `transport` 里。关键不变量：协议版本
//! 固定为 `PROTOCOL_VERSION`；解码失败一律给 [`McpError::Protocol`]，不做静默容错。

use serde_json::{json, Value};

use crate::error::McpError;

/// `initialize` 请求里发送的协议版本。
pub(crate) const PROTOCOL_VERSION: &str = "2024-11-05";

/// MCP server 声明的一个工具。
#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    /// server 认识该工具所用的名字。
    pub name: String,
    /// 展示给模型的描述；server 没给时为空串。
    pub description: String,
    /// 工具参数的 JSON Schema。
    pub input_schema: Value,
}

/// 工具结果里的一个内容块。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpContent {
    /// 内容类型，例如 `text` 或 `image`。
    pub kind: String,
    /// 文本载荷；server 在该内容块里提供 `text` 字段时才有值。
    pub text: Option<String>,
}

/// `tools/call` 响应解码后的载荷。
#[derive(Debug, Clone, PartialEq)]
pub struct CallToolResult {
    /// server 返回的内容块。
    pub content: Vec<McpContent>,
    /// server 报告工具调用本身失败时为 true。
    pub is_error: bool,
}

/// 构造带数字 id 的 JSON-RPC 请求。
pub(crate) fn request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

/// 构造 JSON-RPC 通知：不带 id，也不期待响应。
pub(crate) fn notification(method: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
    })
}

/// 从响应里取出 `result`；若有 `error` 成员则转成 [`McpError::Rpc`]。
pub(crate) fn result_of(response: &Value) -> Result<&Value, McpError> {
    if let Some(error) = response.get("error").filter(|error| !error.is_null()) {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown rpc error");
        return Err(McpError::Rpc {
            code,
            message: message.to_string(),
        });
    }
    response
        .get("result")
        .ok_or_else(|| McpError::Protocol("response has neither result nor error".into()))
}

/// 把 `tools/list` 响应解码成它声明的工具列表。
pub(crate) fn parse_tools(response: &Value) -> Result<Vec<McpTool>, McpError> {
    let result = result_of(response)?;
    let tools = result
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| McpError::Protocol("tools/list result is missing the tools array".into()))?;
    tools
        .iter()
        .map(|tool| {
            let name = tool
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| McpError::Protocol("a tool entry is missing its name".into()))?;
            Ok(McpTool {
                name: name.to_string(),
                description: tool
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                input_schema: tool
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
            })
        })
        .collect()
}

/// 解码 `tools/call` 响应。
pub(crate) fn parse_call_tool_result(response: &Value) -> Result<CallToolResult, McpError> {
    let result = result_of(response)?;
    let content = result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let kind = item.get("type").and_then(Value::as_str)?;
                    Some(McpContent {
                        kind: kind.to_string(),
                        text: item.get("text").and_then(Value::as_str).map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(CallToolResult { content, is_error })
}
