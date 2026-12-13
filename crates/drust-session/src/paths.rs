//! 会话在磁盘上的位置（纯路径计算，不做 IO 判断）。
//!
//! 数据目录默认为 `~/.drust`，可用环境变量覆盖；其下布局为：
//!
//! - `<data>/sessions/<session-id>.jsonl`：追加式日志
//! - `<data>/sessions/<session-id>.jsonl.lock`：单写者锁
//! - `<data>/sessions/.<session-id>.jsonl.tmp`：正在写入的 header
//!
//! 关键不变量：文件名与会话 ID 一一对应，临时文件以 `.` 开头且不以 `.jsonl`
//! 结尾，因此不会被 [list_session_files] 当成会话日志读入。

use std::path::{Path, PathBuf};

use drust_core::SessionId;

use crate::error::Result;

/// 覆盖数据目录的环境变量。
pub const DATA_DIR_ENV: &str = "DRUST_HOME";

/// 未设置环境变量时，在用户主目录下使用的目录名。
pub const DATA_DIR_NAME: &str = ".drust";

/// 存放会话日志的子目录名。
pub const SESSIONS_SUBDIR: &str = "sessions";

/// 会话日志文件的扩展名。
pub const SESSION_SUFFIX: &str = ".jsonl";

/// 解析数据目录，不触碰文件系统。
///
/// 空的环境变量值视为未设置；主目录优先取 `USERPROFILE`（Windows），退回
/// `HOME`，都没有时使用当前目录，保证函数总能返回一个路径。
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(DATA_DIR_ENV) {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(DATA_DIR_NAME)
}

/// `<data>/sessions`。
pub fn sessions_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(SESSIONS_SUBDIR)
}

/// `<data>/sessions/<id>.jsonl`。
pub fn session_file(dir: &Path, id: &SessionId) -> PathBuf {
    dir.join(format!("{}{SESSION_SUFFIX}", id.as_str()))
}

/// `<data>/sessions/<id>.jsonl.lock`。
pub fn lock_file(dir: &Path, id: &SessionId) -> PathBuf {
    dir.join(format!("{}{SESSION_SUFFIX}.lock", id.as_str()))
}

/// `<data>/sessions/.<id>.jsonl.tmp`。
pub fn header_tmp_file(dir: &Path, id: &SessionId) -> PathBuf {
    dir.join(format!(".{}{SESSION_SUFFIX}.tmp", id.as_str()))
}

/// 创建 sessions 目录（已存在时不算错误）。
///
/// # Errors
///
/// 目录无法创建（权限、父路径是文件等）时返回 IO 错误。
pub fn ensure_sessions_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    Ok(())
}

/// 列出目录下所有会话日志文件，按文件名升序返回。
///
/// 目录不存在时返回空列表而不是错误——首次启动时数据目录往往还不存在。隐藏文件
/// （以 `.` 开头）与非 `.jsonl` 文件被跳过，所以锁文件与临时文件不会被误读。
///
/// # Errors
///
/// 目录存在但无法读取时返回 IO 错误。
pub fn list_session_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    if !dir.exists() {
        return Ok(files);
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(SESSION_SUFFIX) {
            continue;
        }
        files.push(path);
    }
    files.sort();
    Ok(files)
}

/// 从日志文件名反推会话 ID；文件名不合法时返回 `None`。
pub fn id_from_file(path: &Path) -> Option<SessionId> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(SESSION_SUFFIX)?;
    SessionId::parse(stem).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // 三种由文件名派生的路径必须能互相区分，且能从日志文件名还原出 ID。
    #[test]
    fn layout_is_flat_and_predictable() {
        let dir = Path::new("D:\\data\\sessions");
        let id = SessionId::parse("session-01234567-89ab-4cde-8f01-234567890abc").unwrap();
        assert_eq!(
            session_file(dir, &id).to_str().unwrap(),
            "D:\\data\\sessions\\session-01234567-89ab-4cde-8f01-234567890abc.jsonl"
        );
        assert!(lock_file(dir, &id)
            .to_str()
            .unwrap()
            .ends_with(".jsonl.lock"));
        assert!(header_tmp_file(dir, &id)
            .to_str()
            .unwrap()
            .ends_with(".session-01234567-89ab-4cde-8f01-234567890abc.jsonl.tmp"));
        assert_eq!(id_from_file(&session_file(dir, &id)), Some(id));
    }
}
