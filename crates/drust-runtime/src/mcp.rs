//! MCP 宿主插件：连接 server、暴露状态、手动重启，并把工具注册进共享工具宿主。
//!
//! 连接必须在调用方最终的 tokio 运行时上完成：`StdioTransport` 连接后没有
//! 后台任务，所有往返读写都在工具调用时 inline `await`，若在临时运行时里
//! 连接，子进程句柄会随该运行时一起失效。
//!
//! 生命周期边界：工具表是每轮装配的一次性快照，所以 `mcp.toml` 的改动与
//! [`McpRuntime::restart`] 都在**下一轮**生效；in-turn 动态增删明确不做。
//!
//! 归属：`runtime-mcp` 行是唯一连接 MCP、提供 [`McpService`] 并往 [ToolHost]
//! 注册 MCP 工具的地方；`runtime-tools` 只收口共享工具表。删掉该行就没有 MCP
//! 能力（服务与工具都不存在），不会退化成空实现。

use std::sync::Arc;

use drust_kernel::{Ctx, Plugin, ServiceKey};
use drust_mcp::{McpHost, McpServerStatus, McpSettings, StateChange};
use drust_presets::{ToolHost, TOOL_HOST_SERVICE};
use drust_tools::Registry;
use serde_json::Value;

use crate::config::{RuntimeConfig, RuntimeError};
use crate::plugin::{apply_error, MCP_PLUGIN_ID};
use crate::services::MCP_SERVICE;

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

    /// 不连接任何 server 的空 runtime；`mcp.toml` 不存在或 MCP 被关闭时使用。
    fn empty() -> Self {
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

/// MCP 插件：拥有连好的宿主，把工具注册进共享 [ToolHost]，并提供 [McpService]。
///
/// 连接与工具收集在构造阶段完成（`build` 是 async 的），`apply` 只做同步的
/// 注册与 provide；工具表是本次装配的快照，下一轮重新装配才看到 `mcp.toml`
/// 的改动或重启结果（B17）。
pub struct McpPlugin {
    service: McpService,
    /// 构造期从就绪 server 收集到的 MCP 工具；apply 时注册进共享工具宿主。
    tools: Registry,
}

impl McpPlugin {
    /// 按配置连接所有 MCP server 并收集就绪 server 的工具。
    ///
    /// `config.mcp = false` 或没有 `mcp.toml` 时得到空宿主（0 个 server）；
    /// `startup = warn|fail` 与 stderr 截断由 [`McpRuntime::start`] 背后的
    /// [McpHost] 负责。就绪 server 的工具在这里收集成快照，装配期间不再变化。
    ///
    /// # Errors
    ///
    /// `mcp.toml` 读不出来或解析失败时返回 [RuntimeError::Mcp]；连接失败的
    /// server 按 B17 留在 host 状态里，不让整个装配失败。
    pub async fn build(config: &RuntimeConfig) -> Result<Self, RuntimeError> {
        let service = McpService(Arc::new(McpRuntime::start(config).await?));
        Self::from_service(service).await
    }

    /// 复用宿主长期持有的 [McpService]，重新收集本次装配的工具快照。
    ///
    /// 连接与 server 状态归宿主；工具表仍按本轮重建（工具行之后才收口），
    /// 因此下一轮工具增删/重连的可见性由宿主刷新 MCP 后再次装配决定。
    ///
    /// # Errors
    ///
    /// 从宿主注册工具时返回 [RuntimeError::Mcp]（例如工具名冲突）。
    pub async fn from_service(service: McpService) -> Result<Self, RuntimeError> {
        let mut tools = Registry::new();
        service.0.register_tools(&mut tools).await?;
        Ok(Self { service, tools })
    }
}

impl Plugin for McpPlugin {
    fn id(&self) -> &'static str {
        MCP_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        drust_plugin_schema::runtime_row_schema(MCP_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[MCP_SERVICE]
    }

    fn requires(&self) -> &'static [ServiceKey] {
        // 工具注册进共享宿主；宿主由 preset-host 插件提供。
        &[TOOL_HOST_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        let host = ctx.require::<ToolHost>()?;
        // 先查冲突再注册：apply 中途失败时不在共享工具表里留下半套 MCP 工具。
        {
            let registry = host.registry();
            for name in self.tools.names() {
                if registry.get(name).is_some() {
                    return Err(apply_error(
                        MCP_PLUGIN_ID,
                        format!("tool `{name}` is already registered"),
                    ));
                }
            }
        }
        for name in self.tools.names() {
            if let Some(tool) = self.tools.get(name) {
                host.registry()
                    .register(tool)
                    .map_err(|source| apply_error(MCP_PLUGIN_ID, source))?;
            }
        }
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! 插件把 MCP 工具注册进共享宿主并提供 McpService 的单元测试。

    use std::sync::Arc;

    use async_trait::async_trait;
    use drust_kernel::{Kernel, Mounted};
    use drust_presets::{HostPlugin, ToolHost};
    use drust_tools::{Tool, ToolContext, ToolError, ToolOutcome};
    use serde_json::{json, Value};

    use super::*;

    struct StubTool;

    #[async_trait]
    impl Tool for StubTool {
        fn name(&self) -> &str {
            "mcp__stub__echo"
        }

        fn description(&self) -> &str {
            "a fake MCP tool"
        }

        fn schema(&self) -> Value {
            json!({"type": "object"})
        }

        async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
            Ok(ToolOutcome::ok("ok"))
        }
    }

    /// apply 把收集到的 MCP 工具注册进共享 ToolHost，并 provide McpService。
    #[tokio::test]
    async fn mcp_plugin_registers_tools_into_the_shared_host_and_provides_the_service() {
        let mut tools = Registry::new();
        tools.register(Arc::new(StubTool)).expect("register stub");
        let plugin = McpPlugin {
            service: McpService(Arc::new(McpRuntime::empty())),
            tools,
        };

        let kernel = Kernel::builder()
            .mount(Mounted::bare(HostPlugin))
            .mount(Mounted::bare(plugin))
            .build()
            .expect("kernel builds");

        assert!(
            kernel.get::<McpService>().is_some(),
            "runtime-mcp provides the McpService"
        );
        let host = kernel.get::<ToolHost>().expect("shared tool host");
        assert!(
            host.registry().names().contains(&"mcp__stub__echo"),
            "the MCP tool must reach the shared tool host"
        );
    }
}
