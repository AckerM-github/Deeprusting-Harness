//! 仅测试用的小工具，由 sandbox seam 及其 Windows 实现共享。
//!
//! 这里只有“建临时目录、Drop 时删掉”这一类需求；正式代码不受影响。

use std::fs;
use std::path::{Path, PathBuf};

/// 系统临时目录下的抛掷型目录。
///
/// 刻意手写：本 crate 不依赖 `tempfile`，测试只需要“建目录、Drop 时删掉”。
pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    /// 在 `std::env::temp_dir()` 下创建一个唯一命名的目录。
    pub fn new(label: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "drust-sandbox-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create test dir");
        Self { path }
    }

    /// 目录路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 创建（或覆盖）一个文件并返回其路径。
    pub fn file(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.path.join(name);
        fs::write(&path, contents).expect("write fixture");
        path
    }
}

// 测试结束即清理；失败也不影响结果，所以忽略删除错误。
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
