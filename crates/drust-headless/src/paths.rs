//! 数据目录约定：DeepRusting 把会话、trace、usage 等持久数据放在哪里。
//!
//! 根目录优先取环境变量 `DRUST_HOME`，否则是 `$USERPROFILE/.drust` 或
//! `$HOME/.drust`；会话日志直接放在 `<data_dir>/sessions/` 下。本模块只做路径
//! 计算与目录创建，不读会话内容，也不做任何清理。

use std::path::{Path, PathBuf};

use crate::error::{HeadlessError, Result};

/// 数据根目录：`DRUST_HOME`，否则 `~/.drust`。
///
/// # Errors
///
/// 两个 home 环境变量都拿不到时返回 [`HeadlessError::NoHome`]。
pub fn data_dir() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("DRUST_HOME") {
        return Ok(PathBuf::from(home));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        return Ok(PathBuf::from(home).join(".drust"));
    }
    Err(HeadlessError::NoHome)
}

/// 会话日志直接放在这个目录下（`<data_dir>/sessions`）。
pub fn sessions_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("sessions")
}

/// 确保会话目录存在，并返回该目录。
///
/// # Errors
///
/// 创建目录失败时透传 [`std::io::Error`]。
pub fn ensure_sessions_dir(data_dir: &Path) -> Result<PathBuf> {
    let dir = sessions_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
