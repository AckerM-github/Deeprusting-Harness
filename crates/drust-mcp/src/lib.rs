//! Bridge between external MCP servers and the local tool registry.
//!
//! MCP servers are separate processes that speak JSON-RPC 2.0 over stdio. This
//! crate spawns them, performs the handshake, lists their tools and adapts each
//! one as a [`drust_tools::Tool`] so the agent loop can call it like any other
//! tool.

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

pub use client::McpClient;
pub use error::McpError;
pub use host::{McpHost, McpServerStatus, McpStartupPolicy, ServerState};
pub use protocol::{CallToolResult, McpContent, McpTool};
pub use tool::{tool_name, McpToolAdapter, MAX_DESCRIPTION_CHARS, MAX_TOOL_NAME_LEN};
pub use transport::{McpTransport, StdioTransport};

/// One MCP server the host can launch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    /// Short name used in adapted tool names and log messages.
    pub name: String,
    /// Program to run.
    pub command: String,
    /// Arguments passed to the program.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables for the child process.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// The parsed contents of an MCP configuration file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpSettings {
    /// Servers to connect to.
    #[serde(default)]
    pub servers: Vec<McpServerConfig>,
    /// What to do when a server fails to start or handshake: `"warn"` keeps it
    /// in `Failed` state and skips its tools, `"fail"` fails the assembly.
    ///
    /// Missing means `"warn"`. The value is validated while parsing, so a typo
    /// is a config error at the offending line instead of a silent fallback.
    #[serde(default, deserialize_with = "deserialize_startup")]
    pub startup: Option<String>,
}

impl McpSettings {
    /// Parse a TOML document with one `[[servers]]` table per server.
    pub fn parse(text: &str) -> Result<McpSettings, McpError> {
        toml::from_str(text).map_err(|error| McpError::Config(error.to_string()))
    }

    /// The host startup policy selected by the `startup` key.
    ///
    /// Missing values mean `Warn`: a server that fails its handshake is kept in
    /// `Failed` state with its stderr tail and skipped, instead of failing the
    /// whole assembly.
    pub fn startup_policy(&self) -> McpStartupPolicy {
        match self.startup.as_deref() {
            Some("fail") => McpStartupPolicy::Fail,
            _ => McpStartupPolicy::Warn,
        }
    }
}

/// Accept only `"warn"` or `"fail"`; the TOML error keeps the position of the
/// offending value.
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

/// Connect to every configured server and register the tools it offers.
///
/// A server that cannot be started, handshaken or listed is logged and skipped;
/// only tools that reached the registry are returned, in registration order.
pub async fn connect_all(
    settings: &McpSettings,
    registry: &mut Registry,
) -> Result<Vec<String>, McpError> {
    connect_all_with(settings, registry, |config| {
        StdioTransport::spawn(config).map(|transport| Arc::new(transport) as Arc<dyn McpTransport>)
    })
    .await
}

/// [`connect_all`] with an injectable launcher, so tests can script transports.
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
