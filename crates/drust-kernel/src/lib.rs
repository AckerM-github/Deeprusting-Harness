//! 插件内核：类型化服务表 + 按依赖排序的启动流程。
//!
//! 内核只负责按依赖顺序装配插件、把插件注册的服务互相转交、并在卸载时按
//! 注册逆序执行清理回调；它不关心会话、模型或工具的语义，那些能力全部由
//! 插件（bundle 条目）提供。本 crate 不依赖 agent/tools，也不读时钟、不做 IO。

mod bundle;
mod config;
mod ctx;
mod error;
mod kernel;
mod plugin;
mod service;
mod validate;

/// 从 bundle 条目与工厂组装插件集合。
pub use bundle::{assemble, Assembly, Bundle, BundleEntry, Factory, PluginKind, Registry};
/// 插件配置的分层合并（RFC 7386）。
pub use config::{merge_patch, ConfigLayers};
/// 插件上下文与清理作用域。
pub use ctx::{Ctx, Scope, Services};
/// 内核错误类型。
pub use error::{BundleError, FailureStage, KernelError, Result};
/// 内核构建、依赖排序与构建报告。
pub use kernel::{
    build, valid_plugin_id, BuildReport, Builder, Kernel, MissingOptional, PluginFailure,
    SkippedPlugin,
};
/// 单个插件接口与挂载项。
pub use plugin::{Mounted, Plugin, PluginContract};
/// 类型化服务契约的身份。
pub use service::ServiceKey;
