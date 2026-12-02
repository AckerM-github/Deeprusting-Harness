//! The JSON-RPC 2.0 messages and payload shapes MCP defines over stdio.
//!
//! MCP is line-delimited: one JSON object per line, each a request, response,
//! or notification. This module only builds outgoing messages and decodes the
//! incoming ones; framing and id matching live in `transport`.

use serde_json::{json, Value};

use crate::error::McpError;

/// Protocol version sent in the `initialize` request.
pub(crate) const PROTOCOL_VERSION: &str = "2024-11-05";

/// One tool advertised by an MCP server.
#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    /// Name the server knows this tool by.
    pub name: String,
    /// Description shown to the model; empty when the server sent none.
    pub description: String,
    /// JSON Schema for the tool arguments.
    pub input_schema: Value,
}

/// One content block in a tool result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpContent {
    /// Content type, such as `text` or `image`.
    pub kind: String,
    /// Text payload; set only when the type is `text`.
    pub text: Option<String>,
}

/// The decoded payload of a `tools/call` response.
#[derive(Debug, Clone, PartialEq)]
pub struct CallToolResult {
    /// Content blocks the server returned.
    pub content: Vec<McpContent>,
    /// True when the server reported that the tool call itself failed.
    pub is_error: bool,
}

/// Build a JSON-RPC request with a numeric id.
pub(crate) fn request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

/// Build a JSON-RPC notification, which carries no id and expects no response.
pub(crate) fn notification(method: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
    })
}

/// Extract `result` from a response, turning an `error` member into [`McpError::Rpc`].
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

/// Decode a `tools/list` response into the tools it advertises.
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

/// Decode a `tools/call` response.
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
