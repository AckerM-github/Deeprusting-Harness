//! 把一个 MCP 工具适配成 [`drust_tools::Tool`]。
//!
//! 本文件只做名称清洗、描述截断与结果内容转换，不负责 server 生命周期；
//! 关键不变量：注册表名恒带 `mcp__` 前缀且长度不超过 `MAX_TOOL_NAME_LEN`，
//! 真正的上游工具名单独保存，调用时原样回传。

use std::sync::Arc;

use async_trait::async_trait;
use drust_tools::{Tool, ToolContext, ToolError, ToolOutcome};
use serde_json::Value;

use crate::client::McpClient;
use crate::error::McpError;
use crate::protocol::McpTool;

/// 注册表接受的工具名最大字节数。
pub const MAX_TOOL_NAME_LEN: usize = 64;

/// 转发给模型的描述最大字符数。
pub const MAX_DESCRIPTION_CHARS: usize = 1024;

/// 每个适配后工具名共有的前缀。
const NAME_PREFIX: &str = "mcp__";

/// 为 `server` 上的 `tool` 生成注册表名。
///
/// 不允许出现在工具名里的字符替换成 `_`，结果按
/// [`MAX_TOOL_NAME_LEN`] 字节截断；因为清洗后的部分都是 ASCII，
/// 截断不会切开多字节字符。
pub fn tool_name(server: &str, tool: &str) -> String {
    let mut name = String::with_capacity(NAME_PREFIX.len() + server.len() + tool.len() + 2);
    name.push_str(NAME_PREFIX);
    push_sanitized(&mut name, server);
    name.push_str("__");
    push_sanitized(&mut name, tool);
    name.truncate(MAX_TOOL_NAME_LEN);
    name
}

/// 追加 `component`，把 `[A-Za-z0-9_-]` 之外的每个字符替换成 `_`。
fn push_sanitized(output: &mut String, component: &str) {
    for character in component.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            output.push(character);
        } else {
            output.push('_');
        }
    }
}

/// 只保留描述的前 [`MAX_DESCRIPTION_CHARS`] 个字符。
fn truncate_description(description: &str) -> &str {
    match description.char_indices().nth(MAX_DESCRIPTION_CHARS) {
        Some((index, _)) => &description[..index],
        None => description,
    }
}

/// 以本地 [`Tool`] 接口呈现的一个 MCP 工具。
pub struct McpToolAdapter {
    client: Arc<McpClient>,
    upstream_name: String,
    name: String,
    description: String,
    schema: Value,
}

impl McpToolAdapter {
    /// 把 `client` 背后 server 上的 `tool` 适配成本地工具。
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
