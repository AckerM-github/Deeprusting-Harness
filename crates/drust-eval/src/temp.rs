//! 尽力而为的唯一临时目录。
//!
//! 刻意不引入依赖：本 crate 不该只为给每个用例一个独立会话目录就拉进 `tempfile`。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// 单调计数器：同一瞬间创建的两个临时目录也能区分开。
static NEXT: AtomicU64 = AtomicU64::new(0);

/// 系统临时目录下的一个目录，Drop 时递归删除。
///
/// 名字混合进程 id、墙钟时间与计数器，对同一账号下并行跑的测试而言足够唯一。
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// 在 `std::env::temp_dir()` 下创建以 `tag` 命名的目录。
    pub(crate) fn create(tag: &str) -> io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "drust-eval-{tag}-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    /// 目录本身。
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

// 尽力删除；失败也不影响测试结果。
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
