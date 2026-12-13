//! 外部 MCP server 与本地工具注册表之间的桥。
//!
//! MCP server 是通过 stdio 说 JSON-RPC 2.0 的独立进程：本 crate 拉起它们、完成
//! `initialize` 握手、列出工具，并把每个工具适配成 [`drust_tools::Tool`]。本 crate
//! 不实现 MCP 的其余能力（资源、提示、采样），只做工具桥接；单个 server 失败时
//! 记日志后跳过，不影响其他 server。

mod client;
mod error;
mod host;
mod protocol;
mod tool;
mod transport;

use std::collections::BTreeMap;
use std::sync::Arc;

use drust_tools::{Registry, Tool};
use serde::Deserialize;

/// 单个 MCP server 的有状态客户端。
pub use client::McpClient;
/// MCP 桥接可能返回的全部错误。
pub use error::McpError;
/// 管理多个 server 的 host、状态快照与启动策略。
pub use host::{
    McpHost, McpServerStatus, McpStartupPolicy, ServerState, StateChange, StateListener,
};
/// JSON-RPC 载荷解码后的协议类型。
pub use protocol::{CallToolResult, McpContent, McpTool};
/// 工具适配器与工具名/描述的公开上限。
pub use tool::{tool_name, McpToolAdapter, MAX_DESCRIPTION_CHARS, MAX_TOOL_NAME_LEN};
/// 传输层 seam 及其 stdio 实现。
pub use transport::{McpTransport, StdioTransport};

/// host 可以启动的一个 MCP server。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    /// 短名，用于拼装工具名与日志消息。
    pub name: String,
    /// 要运行的程序。
    pub command: String,
    /// 传给该程序的参数。
    #[serde(default)]
    pub args: Vec<String>,
    /// 子进程额外的环境变量。
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// 解析后的 MCP 配置文件内容。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpSettings {
    /// 要连接的 server 列表。
    #[serde(default)]
    pub servers: Vec<McpServerConfig>,
    /// server 启动或握手失败时的策略：`"warn"` 保留 `Failed` 状态并跳过其工具，
    /// `"fail"` 在首个失败后停止实际启动其余 server（剩余者以 skipped 失败记入状态表）。
    ///
    /// 缺省即 `"warn"`；取值在解析期校验，写错会在出错行报配置错误，
    /// 而不是静默回落。
    #[serde(default, deserialize_with = "deserialize_startup")]
    pub startup: Option<String>,
}

impl McpSettings {
    /// 解析 TOML 文档，每个 server 对应一个 `[[servers]]` 表。
    ///
    /// # Errors
    ///
    /// TOML 语法错误、未知字段或非法的 `startup` 取值都返回
    /// [`McpError::Config`]，错误文本带上 TOML 的位置信息。
    pub fn parse(text: &str) -> Result<McpSettings, McpError> {
        toml::from_str(text).map_err(|error| McpError::Config(error.to_string()))
    }

    /// `startup` 键选出的 host 启动策略。
    ///
    /// 缺省为 `Warn`：握手失败的 server 保留 `Failed` 状态与 stderr 尾部并被
    /// 跳过，而不是让整个装配失败。
    pub fn startup_policy(&self) -> McpStartupPolicy {
        match self.startup.as_deref() {
            Some("fail") => McpStartupPolicy::Fail,
            _ => McpStartupPolicy::Warn,
        }
    }
}

/// 只接受 `"warn"` 或 `"fail"`；TOML 报错会保留出错值的位置。
fn deserialize_startup<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let startup = Option::<String>::deserialize(deserializer)?;
    match startup.as_deref() {
        None | Some("warn") | Some("fail") => Ok(startup),
        Some(other) => Err(serde::de::Error::custom(format!(
            "startup must be \"warn\" or \"fail\", got \"{other}\""
        ))),
    }
}

/// 连接每个配置好的 server，并注册它提供的工具。
///
/// 启动、握手或列工具失败的 server 记一条日志后跳过；只返回真正注册进注册表
/// 的工具名，顺序与注册顺序一致。
///
/// # Errors
///
/// 目前不会返回 `Err`：单个 server 的失败按跳过处理。保留 `Result` 是为了
/// 与 [`McpHost`] 的启动路径保持同一形状。
pub async fn connect_all(
    settings: &McpSettings,
    registry: &mut Registry,
) -> Result<Vec<String>, McpError> {
    connect_all_with(settings, registry, |config| {
        StdioTransport::spawn(config).map(|transport| Arc::new(transport) as Arc<dyn McpTransport>)
    })
    .await
}

/// 与 [`connect_all`] 相同，但可注入启动器，让测试用脚本化传输层。
pub(crate) async fn connect_all_with(
    settings: &McpSettings,
    registry: &mut Registry,
    launch: impl Fn(&McpServerConfig) -> Result<Arc<dyn McpTransport>, McpError>,
) -> Result<Vec<String>, McpError> {
    let mut registered = Vec::new();
    for config in &settings.servers {
        let transport = match launch(config) {
            Ok(transport) => transport,
            Err(error) => {
                tracing::warn!(server = %config.name, error = %error, "skipping mcp server that failed to start");
                continue;
            }
        };
        let client = match McpClient::start(config.name.clone(), transport).await {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(server = %config.name, error = %error, "skipping mcp server that failed to handshake");
                continue;
            }
        };
        let tools = match client.list_tools().await {
            Ok(tools) => tools,
            Err(error) => {
                tracing::warn!(server = %config.name, error = %error, "skipping mcp server that failed to list tools");
                continue;
            }
        };
        for tool in tools {
            let adapter = McpToolAdapter::new(client.clone(), &tool);
            let name = adapter.name().to_string();
            match registry.register(Arc::new(adapter)) {
                Ok(()) => registered.push(name),
                Err(error) => {
                    tracing::warn!(server = %config.name, tool = %name, error = %error, "skipping mcp tool the registry rejected");
                }
            }
        }
    }
    Ok(registered)
}

#[cfg(test)]
mod tests;
