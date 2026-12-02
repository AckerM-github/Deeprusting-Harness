//! Sandbox path checks shared by the built-in tools.
//!
//! A tool that touches the filesystem asks the sandbox first, so a denial
//! surfaces as [`ToolError::Denied`] before anything is read or written.

use std::path::Path;

use drust_tools::{Result, ToolContext, ToolError};

/// Ask the sandbox whether this call may touch `path`.
///
/// A path that does not exist yet cannot be checked, so writes are checked
/// against the nearest existing ancestor; that is also what prevents creating
/// files outside the workspace.
pub(crate) fn guard(
    ctx: &ToolContext,
    path: &Path,
    access: drust_sandbox::PathAccess,
) -> Result<()> {
    let Some(sandbox) = ctx.sandbox() else {
        return Ok(());
    };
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
