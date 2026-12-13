//! 内置工具共用的沙箱路径检查。
//!
//! 任何要碰文件系统的工具都先问沙箱，因此拒绝会以 [ToolError::Denied] 的形式
//! 在读/写发生之前冒出来（fail-closed）。
//! 本文件只做检查，不执行读写，也不修改路径。

use std::path::Path;

use drust_tools::{Result, ToolContext, ToolError};

/// 询问沙箱：本次调用是否可以碰 `path`。
///
/// 尚不存在的路径无法直接检查，所以对写操作改用“最近的已存在祖先”去检查；
/// 这也正是阻止在工作区外新建文件的关键。
///
/// # Errors
///
/// 沙箱拒绝时返回 [ToolError::Denied]。未挂沙箱时一律放行（权限由上层策略兜底）。
pub(crate) fn guard(
    ctx: &ToolContext,
    path: &Path,
    access: drust_sandbox::PathAccess,
) -> Result<()> {
    let Some(sandbox) = ctx.sandbox() else {
        return Ok(());
    };
    // 向上找到第一个真实存在的祖先；到根仍不存在就用最后那个探针路径。
    let mut probe = path.to_path_buf();
    loop {
        if probe.exists() {
            break;
        }
        match probe.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => probe = parent.to_path_buf(),
            _ => break,
        }
    }
    sandbox
        .check_path(&probe, access)
        .map_err(|err| ToolError::Denied(err.to_string()))
}
