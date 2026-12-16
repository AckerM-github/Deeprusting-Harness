//! 预设（presets）：声明式插件行的叠层、清单与工具行工厂。
//!
//! 一个预设 = `drust_kernel` bundle 格式里的一个具名 bundle + 一套叠层规则。
//! 内置预设编译期取自仓库 `presets/` 目录（见 [builtin_names]），随后可被数据目录里的
//! 用户文件打补丁：内置预设 → `presets/<name>.toml`（存在时）→
//! `plugins.toml`（存在时）。
//!
//! 后一层通过重复插件 id 覆盖前一层：config 合并补丁，`critical` 取或，
//! `before`/`after` 仅在后一层显式给出时替换，`inactive` 显式给出时覆盖
//! （`true` 停用、`false` 重新启用），行位置沿用首次出现的顺序。
//! 装配从不回写任何文件，因此同一预设反复加载结果一致、不产生文件。
//!
//! [load] 只叠层并返回声明式行（[Preset]），不再自建 kernel；工具行由 runtime
//! 挂到主 kernel，或由 [tool_registry] 为评测等不含 provider 的宿主直接构建工具表。
//! 行带 `kind`：`tool` 行由本 crate 的工具工厂构建，`runtime` 行由 runtime 工厂注册表装配。
//! 旧的上下文策略行（`runtime-asker` 等）在层加载时由 [normalize_legacy_layers] 迁移为
//! 合并后的 `runtime-policy` 行配置；迁移不写文件。

/// 预设加载与装配过程中的错误类型。
pub mod error;
/// 共享工具宿主服务：工具插件都往这里注册。
pub mod host;
/// 插件清单与用户层补丁的读写。
pub mod inventory;
/// 预设的叠层、加载与工具表预览。
pub mod preset;
/// 内置工具插件组及其工厂。
pub mod tools;

/// 预设加载/装配错误。
pub use error::PresetError;
/// 持有共享工具表的 kernel 服务与提供它的宿主插件。
pub use host::{HostPlugin, ToolHost, HOST_PLUGIN_ID, TOOL_HOST_SERVICE};
/// 宿主展示插件清单、写回用户层补丁用的类型与入口。
pub use inventory::{
    inventory, save_plugin_patch, PluginInventory, PluginPatch, PluginReport, PluginRow,
};
/// 预设加载入口与结果类型。
pub use preset::{
    builtin_names, layers, load, load_with, locate_failure_in_layers, locate_plugin_line,
    normalize_legacy_layers, tool_registry, Preset, PresetOptions,
};
/// 本 crate 内置的工具插件组与工具行工厂入口。
pub use tools::{
    build_tool_plugin, tool_factory_names, FsTools, NoopPlugin, RunCodeTools, ShellTools, WebTools,
};

/// 本 crate 随附预设所用的插件工厂注册表。
///
/// `fs` 构造 [FsTools]，`shell` 构造 [ShellTools]，`web_fetch` 构造 [WebTools]，
/// `agent` 构造 [crate::tools::AgentTools]，`run_code` 构造默认不注册工具的
/// [RunCodeTools]，`noop` 构造 id 为 `tool-noop`、不注册任何工具的 [NoopPlugin]。
/// 工厂会拒绝解析不了的配置；失败带上插件 id，表现为 [PresetError::Kernel]
/// （用户层则表现为带文件路径的 [PresetError::Toml]）。
pub fn factory_registry() -> drust_kernel::Registry {
    tools::factory_registry()
}
