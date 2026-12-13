//! 沙箱 seam：一个沙箱允许什么，以及一次命令如何启动。
//!
//! 本 crate 刻意与平台无关，不含任何 OS API；具体隔离实现在 `drust-sandbox-windows` 等兄弟 crate，
//! [`PathGuardSandbox`] 是可移植兜底，只执行路径策略并拒绝真正启动进程。
//! 策略层（[`SandboxMode`]/[`PathAccess`]/[`check_path`]）只有一份定义；执行层是 [`Sandbox`] trait
//! 与 [`CommandSpec`]/[`CommandOutput`]，[`Sandbox::run`] 同步阻塞，失败一律 fail-closed 并返回 [`SandboxError`]。

mod error;
mod path;
mod path_guard;
mod spec;
mod unrestricted;

#[cfg(test)]
mod test_support;

/// 沙箱错误类型。
pub use error::SandboxError;
/// 唯一的路径策略实现。
pub use path::check_path;
/// 可移植兜底沙箱：只查路径，不启动进程。
pub use path_guard::PathGuardSandbox;
/// 策略与命令规格类型。
pub use spec::{CommandOutput, CommandSpec, PathAccess, SandboxMode};
/// 无隔离的逃生舱实现。
pub use unrestricted::Unrestricted;

use std::path::Path;

/// 能回答路径问题并运行一条命令的沙箱。
///
/// 实现须 `Send + Sync`，以便一个会话在多个工作线程间共享同一个值。`run` 会阻塞调用线程，
/// 直到子进程退出或超时。
pub trait Sandbox: Send + Sync {
    /// 实现自身的稳定名字，例如 `"unrestricted"`。
    fn name(&self) -> &'static str;

    /// 本沙箱执行的模式。
    fn mode(&self) -> SandboxMode;

    /// 检查 `path` 是否可用 `access` 访问。
    ///
    /// # Errors
    ///
    /// 必须 fail-closed：任何未被显式允许的访问都返回 [`SandboxError::Denied`]。
    fn check_path(&self, path: &Path, access: PathAccess) -> Result<(), SandboxError>;

    /// 运行一条命令，捕获 stdout 与 stderr。
    ///
    /// 超过 [`CommandSpec::timeout_ms`] 的命令会被杀死，结果记为
    /// [`CommandOutput { timed_out: true, status: None, .. }`]，而不是错误：
    /// 已捕获的部分输出仍然有用。[`SandboxError::Timeout`] 只保留给“超时无法被
    /// *强制执行*”的情况。
    ///
    /// [`CommandOutput { timed_out: true, status: None, .. }`]: CommandOutput
    fn run(&self, spec: &CommandSpec) -> Result<CommandOutput, SandboxError>;
}
