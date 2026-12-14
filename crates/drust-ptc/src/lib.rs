//! PTC 执行器：模型只写一段程序，程序里调工具，宿主执行程序并把工具结果回灌。
//!
//! 本 crate 是 `drust-agent` 的 [`drust_agent::ToolExecutor`] 的第二种实现（与
//! `NativeExecutor` 平级）：模型只看到一个 `run_code` 工具；程序交给
//! [`CodeRunner`] 执行（默认 [`NodeRunner`] 用本机 `node` 子进程跑），程序里的
//! 每次工具调用都经 [`ToolBridge`] 回到宿主、查 [`drust_tools::Registry`] 执行，
//! 再把结果写回程序。
//!
//! 边界：不内嵌 JS 引擎（node 是外部进程）、不复制工具实现（工具调用照常过
//! `Registry`，因此沙箱仍由 `ToolContext` 携带的实现决定）、不自己审批
//! （`run_code` 的审批口径见 [`PtcExecutor::approval_policy`]，放行与否在外层）。
//! 也正因为它把「工具调用」变成「程序里的普通函数调用」，本 crate **不属于默认
//! 启用的能力**：默认预设里 `runtime-ptc` 行是关闭的，只有显式启用（`--ptc`
//! 或预设行配置）时由 runtime 装配 `PtcExecutor`。
//!
//! CodeRunner 后端按名字注册在 [`CodeRunnerRegistry`]；默认只有 `node`，替换或
//! 新增后端只需注册一个 [`CodeRunnerFactory`] 并在 `runtime-ptc` 行里选名。
//!
//! 关键不变量：一次 `execute` 内按输入顺序串行执行（PTC 不并发跑多段程序）；
//! 程序能调用的工具必须在装配期显式放行，默认放行集为空（fail-closed）；取消或
//! 超时都会杀掉 node 子进程，不会留下孤儿进程。

mod backends;
mod bridge;
mod error;
mod executor;
mod node;

#[cfg(test)]
mod fixtures;

/// 可替换的 CodeRunner 后端注册表与默认 node 工厂。
pub use backends::{CodeRunnerFactory, CodeRunnerRegistry, NodeRunnerFactory};
/// 程序与宿主工具之间的桥：`CodeRunner` 用它把工具调用交回宿主。
pub use bridge::{ToolBridge, ToolReply};
/// PTC 侧失败类型与结果别名。
pub use error::{PtcError, Result};
/// `ToolExecutor` 实现、可替换的 `CodeRunner` 与程序产出类型。
pub use executor::{
    CodeResult, CodeRunner, PtcExecutor, RunCodeTool, APPROVAL_POLICY, RUN_CODE,
    RUN_CODE_DESCRIPTION,
};
/// 默认的 node 子进程运行时与 node 探测。
pub use node::{discover_node, NodeRunner};
