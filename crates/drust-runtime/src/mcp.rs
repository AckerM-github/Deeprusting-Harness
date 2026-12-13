//! MCP host：连接 server、暴露状态、手动重启，并把工具注册进 registry。
//!
//! 连接必须在调用方最终的 tokio 运行时上完成：`StdioTransport` 连接后没有
//! 后台任务，所有往返读写都在工具调用时 inline `await`，若在临时运行时里
//! 连接，子进程句柄会随该运行时一起失效。
//!
//! 生命周期边界：工具表是每轮装配的一次性快照，所以 `mcp.toml` 的改动与
//! [`McpRuntime::restart`] 都在**下一轮**生效；in-turn 动态增删明确不做。

use std::sync::Arc;

use drust_kernel::{Ctx, Plugin};
use drust_mcp::{McpHost, McpServerStatus, McpSettings, StateChange};
use drust_tools::Registry;
use serde_json::Value;

use crate::config::{RuntimeConfig, RuntimeError};
use crate::plugin::MCP_PLUGIN_ID;

/// MCP 宿主：一个进程里只建一次，状态与重连对调用方可见。
pub struct McpRuntime {
    /// `config.mcp = false` 或没有 `mcp.toml` 时为 `None`，此时所有操作都是空操作。
    host: Option<Arc<McpHost>>,
    /// 已解析的 `mcp.toml`（空 runtime 时为缺省值），用于诊断 `startup`。
    settings: McpSettings,
    /// 尚未写进会话日志的状态转换：启动期的加上之后 add/remove/restart 产生的。
    /// 装配层在拿到会话写入器后调用 [`McpRuntime::take_transitions`] 把它们落到日志。
    transitions: Arc<std::sync::Mutex<Vec<StateChange>>>,
}

impl McpRuntime {
    /// 读 `<data_dir>/mcp.toml`，按 `startup`（缺省 warn）选择策略并连接所有 server。
    ///
    /// 没有开启 MCP、或数据目录里没有 `mcp.toml` 时得到空 runtime
    /// （[`McpRuntime::server_count`] 为 0），这不算错误：配置缺省就是没有 MCP。
    /// `startup = "warn"` 时连接失败的 server 记 `Failed` 状态后跳过；
    /// `"fail"` 时见 [`drust_mcp::McpStartupPolicy::Fail`]。
    pub async fn start(config: &RuntimeConfig) -> Result<Self, RuntimeError> {
        if !config.mcp {
            return Ok(Self::empty());
        }
        let path = config.data_dir.join("mcp.toml");
        if !path.exists() {
            return Ok(Self::empty());
        }
        let text = std::fs::read_to_string(&path)?;
        let settings = McpSettings::parse(&text)
            .map_err(|error| RuntimeError::Mcp(format!("{}: {error}", path.display())))?;
        let host = McpHost::start(&settings, settings.startup_policy()).await;
        // 启动期的 starting/ready/failed 先收进队列，之后的变化走回调入同一个队列。
        let transitions = Arc::new(std::sync::Mutex::new(host.take_transitions()));
        let pending = Arc::clone(&transitions);
        host.set_listener(Arc::new(move |change| {
            if let Ok(mut queue) = pending.lock() {
                queue.push(change);
            }
        }));
        Ok(Self {
            host: Some(Arc::new(host)),
            settings,
            transitions,
        })
    }

    /// 不连接任何 server 的空 runtime；装配层拿不到配置时用它兜底。
    pub fn empty() -> Self {
        Self {
            host: None,
            settings: McpSettings::default(),
            transitions: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    /// 当前所有已配置 server 的状态快照（失败与就绪都算），按名字排序。
    pub fn status(&self) -> Vec<McpServerStatus> {
        self.host
            .as_ref()
            .map(|host| host.status())
            .unwrap_or_default()
    }

    /// 重新拉起一个 server，并重新握手、列工具；状态在下一轮装配里生效。
    ///
    /// 未知名字或没有 host 时报 [`RuntimeError::Mcp`]。
    pub async fn restart(&self, name: &str) -> Result<(), RuntimeError> {
        let host = self.host.as_ref().ok_or_else(|| {
            RuntimeError::Mcp(format!(
                "unknown mcp server `{name}` (no mcp.toml or MCP disabled)"
            ))
        })?;
        host.restart(name)
            .await
            .map_err(|error| RuntimeError::Mcp(error.to_string()))
    }

    /// 把当前 `Ready` server 的工具注册进 registry，返回注册的工具名。
    ///
    /// 失败的 server 不会让这里失败（沿用 `connect_all` 的语义），它的状态
    /// 留在 [`McpRuntime::status`] 里。
    pub async fn register_tools(&self, tools: &mut Registry) -> Result<Vec<String>, RuntimeError> {
        let Some(host) = self.host.as_ref() else {
            return Ok(Vec::new());
        };
        host.register_tools(tools)
            .await
            .map_err(|error| RuntimeError::Mcp(error.to_string()))
    }

    /// host 里的 server 数量（失败与就绪都算）。
    pub fn server_count(&self) -> usize {
        self.status().len()
    }

    /// 取走尚未写进会话日志的状态转换（启动期与之后的增删/重连都在这里）。
    pub fn take_transitions(&self) -> Vec<StateChange> {
        self.transitions
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default()
    }
}

impl std::fmt::Debug for McpRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpRuntime")
            .field("servers", &self.server_count())
            .field("startup", &self.settings.startup)
            .finish()
    }
}

/// 类型化服务：MCP 宿主。
#[derive(Clone, Debug)]
pub struct McpService(
    /// 共享的宿主。
    pub Arc<McpRuntime>,
);

/// MCP 插件：把宿主放进 kernel 服务表。
pub struct McpPlugin {
    service: McpService,
}

impl McpPlugin {
    /// 用已经连接好的宿主构建插件。
    pub fn build(mcp: McpService) -> Self {
        Self { service: mcp }
    }
}

impl Plugin for McpPlugin {
    fn id(&self) -> &'static str {
        MCP_PLUGIN_ID
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        // `runtime-tools` 先 apply 并 provide 真正连好的 McpService；本行自带的
        // 空宿主只是兜底（单独挂 runtime-mcp 行时），绝不能覆盖已有服务。
        if !ctx.has::<McpService>() {
            ctx.provide(self.service.clone());
        }
        Ok(())
    }
}
