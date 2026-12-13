//! 读取 `<data_dir>/mcp.toml` 并连接 MCP server。
//!
//! 连接必须在调用方最终的 tokio 运行时上完成：`StdioTransport` 连接后没有
//! 后台任务，所有往返读写都在工具调用时 inline `await`，若在临时运行时里
//! 连接，子进程句柄会随该运行时一起失效。

use std::sync::Arc;

use drust_kernel::{Ctx, Plugin};
use drust_mcp::{connect_all, McpSettings};
use drust_tools::{Registry, Tool};
use serde_json::Value;

use crate::config::{RuntimeConfig, RuntimeError};
use crate::plugin::MCP_PLUGIN_ID;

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

/// MCP server 表的占位实现。
///
/// B5 会把已连接 server 的生命周期放进来（连接、重连、列工具）；在那之前
/// McpService 只需要存在，让插件行与 kernel 服务表先定型。
#[derive(Debug, Default)]
pub struct McpHost {
    servers: usize,
}

impl McpHost {
    /// 空 host。
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前 host 里的 server 数量；B5 之前恒为 0。
    pub fn servers(&self) -> usize {
        self.servers
    }
}

/// 类型化服务：MCP host。
#[derive(Clone, Debug)]
pub struct McpService(
    /// 共享的 host。
    pub Arc<McpHost>,
);

/// MCP 插件：把 host 放进 kernel 服务表。
pub struct McpPlugin {
    service: McpService,
}

impl McpPlugin {
    /// 构造一个空 host 插件。
    pub fn build() -> Self {
        Self {
            service: McpService(Arc::new(McpHost::new())),
        }
    }
}

impl Plugin for McpPlugin {
    fn id(&self) -> &'static str {
        MCP_PLUGIN_ID
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        ctx.provide(self.service.clone());
        Ok(())
    }
}
