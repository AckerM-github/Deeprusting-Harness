//! 共享的工具宿主服务。
//!
//! `ToolHost` 是一个 kernel 服务，内部持有一张可共享的工具表。
//! 每个工具插件在 `apply` 时 `require::<ToolHost>()` 并加锁注册。
//! 不负责审批、日志或工具执行，只做注册点的汇合。
//! 关键不变量：克隆宿主共享同一张表；锁被 poison 时恢复内层数据而不是 panic。

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use drust_kernel::{Ctx, Plugin, Result as KernelResult, ServiceKey};
use drust_tools::Registry;
use serde_json::Value;

use crate::PresetError;

/// 提供 [ToolHost] 的宿主插件 id；工具插件都显式依赖它。
pub const HOST_PLUGIN_ID: &str = "preset-host";

/// `ToolHost` 的类型化服务契约；工具行与 runtime 的 tools/MCP 插件共用。
pub const TOOL_HOST_SERVICE: ServiceKey = ServiceKey::of::<ToolHost>("ToolHost");

/// 持有工具表的 kernel 服务，工具插件都往这里注册。
///
/// kernel 按类型分发服务，所以工具插件用 `ctx.require::<ToolHost>()` 取到它，
/// 加锁后再注册自己的工具。克隆出的宿主共享同一张工具表。
#[derive(Clone, Debug)]
pub struct ToolHost(Arc<Mutex<Registry>>);

impl ToolHost {
    /// 用一张现成的工具表包出一个宿主。
    pub fn new(registry: Registry) -> Self {
        Self(Arc::new(Mutex::new(registry)))
    }

    /// 锁定共享工具表。
    ///
    /// 锁被 poison 时恢复内层数据而不是 panic：某个插件注册途中 panic，
    /// 不应让其余工具全部不可达。panic 之前已注册的工具会保留。
    pub fn registry(&self) -> MutexGuard<'_, Registry> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 把工具表从宿主里取出来。
    ///
    /// 若还有其他宿主共享这张表，就克隆一份返回；两条路径都成功，
    /// 调用方总能拿到归自己所有的表。
    ///
    /// # Errors
    ///
    /// 仅当独占拿到 mutex 且它已被 poison 时返回 [PresetError::Poisoned]。
    pub fn into_registry(self) -> Result<Registry, PresetError> {
        match Arc::try_unwrap(self.0) {
            Ok(mutex) => mutex.into_inner().map_err(|_| PresetError::Poisoned),
            Err(shared) => Ok(shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()),
        }
    }
}

/// 安装一个空 [ToolHost] 服务的宿主插件。
///
/// 由装配器（runtime）在主 kernel 上挂载一次，保证工具插件在第一次
/// [Plugin::apply] 时就能取到该服务。它不贡献任何工具。
pub struct HostPlugin;

impl Plugin for HostPlugin {
    fn id(&self) -> &'static str {
        HOST_PLUGIN_ID
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[TOOL_HOST_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> KernelResult<()> {
        ctx.provide(ToolHost::new(Registry::new()))?;
        Ok(())
    }
}
