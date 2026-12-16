//! 拦截器服务插件：把循环内拦截器注册表放进 kernel 服务表。
//!
//! 本模块只提供 `InterceptorService`（共享注册表）与 `InterceptorPlugin`（把服务
//! provide 给 kernel），不构造任何拦截器，也不实现策略。`runtime-agent` 行应声明
//! 对 `runtime-interceptors` 的可选依赖，在 apply 时从服务表取 `InterceptorService`
//! 并把共享注册表交给 `AgentSpec::interceptors`；循环每轮 run 开头快照，回合中途
//! 的增删不生效。
//!
//! 关键不变量：注册表只有一份共享引用；插件行被删除时服务缺失，循环退化为无拦截
//! 器直通，不能 panic，也不能静默装一个空实现冒充已经装配。

use std::sync::Arc;

use drust_agent::InterceptorRegistry;
use drust_kernel::{Ctx, Plugin, Result, ServiceKey};
use serde_json::Value;

use crate::services::INTERCEPTOR_SERVICE;

/// 拦截器服务插件行/工厂的建议 id，与预设里的 runtime 行对应。
pub const INTERCEPTOR_PLUGIN_ID: &str = "runtime-interceptors";

/// 运行时提供的拦截器注册表服务。
#[derive(Clone)]
pub struct InterceptorService(pub Arc<InterceptorRegistry>);

impl InterceptorService {
    /// 用一份共享注册表构造服务。
    pub fn new(registry: Arc<InterceptorRegistry>) -> Self {
        Self(registry)
    }

    /// 共享的注册表引用；在这里增删只影响之后的快照。
    pub fn registry(&self) -> &Arc<InterceptorRegistry> {
        &self.0
    }
}

/// 拦截器服务插件：把注册表 provide 给 kernel。
pub struct InterceptorPlugin {
    service: InterceptorService,
}

impl InterceptorPlugin {
    /// 用已构造好的服务创建插件。
    pub fn new(service: InterceptorService) -> Self {
        Self { service }
    }

    /// 用一个全新的空注册表创建插件。
    pub fn empty() -> Self {
        Self::new(InterceptorService::new(
            Arc::new(InterceptorRegistry::new()),
        ))
    }
}

impl Plugin for InterceptorPlugin {
    fn id(&self) -> &'static str {
        INTERCEPTOR_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        drust_plugin_schema::runtime_row_schema(INTERCEPTOR_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[INTERCEPTOR_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> Result<()> {
        ctx.provide(self.service.clone())?;
        Ok(())
    }
}
