//! Adapter that exposes one MCP tool as a [`drust_tools::Tool`].

use std::sync::Arc;

use async_trait::async_trait;
use drust_tools::{Tool, ToolContext, ToolError, ToolOutcome};
use serde_json::Value;

use crate::client::McpClient;
use crate::error::McpError;
use crate::protocol::McpTool;

/// Longest tool name the registry accepts.
pub const MAX_TOOL_NAME_LEN: usize = 64;

/// Longest description forwarded to the model.
pub const MAX_DESCRIPTION_CHARS: usize = 1024;

/// Prefix every adapted tool name carries.
const NAME_PREFIX: &str = "mcp__";

/// Build the registry name for `tool` on `server`.
///
/// Characters a tool name may not contain become `_`, and the result is cut to
/// [`MAX_TOOL_NAME_LEN`] bytes. Because the sanitized parts are ASCII the cut
/// never splits a character.
pub fn tool_name(server: &str, tool: &str) -> String {
    let mut name = String::with_capacity(NAME_PREFIX.len() + server.len() + tool.len() + 2);
    name.push_str(NAME_PREFIX);
    push_sanitized(&mut name, server);
    name.push_str("__");
    push_sanitized(&mut name, tool);
    name.truncate(MAX_TOOL_NAME_LEN);
    name
}

/// Append `component` with every character outside `[A-Za-z0-9_-]` replaced.
fn push_sanitized(output: &mut String, component: &str) {
    for character in component.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            output.push(character);
        } else {
            output.push('_');
        }
    }
}

/// Keep the first [`MAX_DESCRIPTION_CHARS`] characters of a description.
fn truncate_description(description: &str) -> &str {
    match description.char_indices().nth(MAX_DESCRIPTION_CHARS) {
        Some((index, _)) => &description[..index],
        None => description,
    }
}

/// One MCP tool presented through the local [`Tool`] interface.
pub struct McpToolAdapter {
    client: Arc<McpClient>,
    upstream_name: String,
    name: String,
    description: String,
    schema: Value,
}

impl McpToolAdapter {
    /// Adapt `tool` from the server behind `client`.
    pub fn new(client: Arc<McpClient>, tool: &McpTool) -> Self {
        Self {
            name: tool_name(client.server(), &tool.name),
            description: truncate_description(&tool.description).to_string(),
            schema: tool.input_schema.clone(),
            upstream_name: tool.name.clone(),
            client,
        }
    }
}

#[async_trait]
impl Tool for McpToolAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> drust_tools::Result<ToolOutcome> {
        match self.client.call_tool(&self.upstream_name, args).await {
            Ok(result) => {
                let content = result
                    .content
                    .iter()
                    .filter(|item| item.kind == "text")
                    .filter_map(|item| item.text.as_deref())
                    .collect::<Vec<_>>()
                    .join("\n");
                if result.is_error {
                    Ok(ToolOutcome::error(content))
                } else {
                    Ok(ToolOutcome::ok(content))
                }
            }
            Err(McpError::Rpc { code, message }) => Ok(ToolOutcome::error(format!(
                "mcp rpc error {code}: {message}"
            ))),
            Err(error) => Err(ToolError::Io(format!("mcp tool call failed: {error}"))),
        }
    }
}
