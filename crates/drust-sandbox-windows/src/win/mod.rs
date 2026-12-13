//! [`crate::WindowsSandbox`] 背后的 Windows 实现细节。
//!
//! 各子模块按职责拆分：ACL 编辑、环境块、句柄所有权、进程启动、SID 与受限令牌。

pub(crate) mod acl;
pub(crate) mod env;
pub(crate) mod handle;
pub(crate) mod process;
pub(crate) mod sid;
pub(crate) mod token;
pub(crate) mod util;

/// 运行入口：由 [`crate::WindowsSandbox`] 按模式调用。
pub(crate) use process::run;
