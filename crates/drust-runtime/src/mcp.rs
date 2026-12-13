//! 读取 `<data_dir>/mcp.toml` 并连接 MCP server。
//!
//! 连接必须在调用方最终的 tokio 运行时上完成：`StdioTransport` 连接后没有
//! 后台任务，所有往返读写都在工具调用时 inline `await`，若在临时运行时里
//! 连接，子进程句柄会随该运行时一起失效。

use std::sync::Arc;

use drust_mcp::{connect_all, McpSettings};
use drust_tools::{Registry, Tool};

use crate::config::{RuntimeConfig, RuntimeError};

/// 按配置连接 MCP，返回适配成工具的对象。
///
/// 没有开启 MCP、或数据目录里没有 `mcp.toml` 时返回空列表。
pub(crate) async fn connect(config: &RuntimeConfig) -> Result<Vec<Arc<dyn Tool>>, RuntimeError> {
    if !config.mcp {
        return Ok(Vec::new());
    }
    let path = config.data_dir.join("mcp.toml");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path)?;
    let settings = McpSettings::parse(&text)
        .map_err(|error| RuntimeError::Mcp(format!("{}: {error}", path.display())))?;
    let mut registry = Registry::new();
    connect_all(&settings, &mut registry)
        .await
        .map_err(|error| RuntimeError::Mcp(format!("{}: {error}", path.display())))?;
    let names: Vec<String> = registry.names().into_iter().map(str::to_string).collect();
    Ok(names
        .into_iter()
        .filter_map(|name| registry.get(&name))
        .collect())
}
