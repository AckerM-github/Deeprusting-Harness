//! Small test-only helpers shared by the seam and its Windows implementation.

use std::fs;
use std::path::{Path, PathBuf};

/// A throw-away directory under the system temp dir.
///
/// Deliberately hand-rolled: the crate has no `tempfile` dependency, and tests
/// only need "create a directory, delete it on drop".
pub struct TestDir {
    path: PathBuf,
}

impl TestDir {
    /// Create a uniquely named directory under `std::env::temp_dir()`.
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

    /// The directory path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Create (or overwrite) a file with `contents` and return its path.
    pub fn file(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.path.join(name);
        fs::write(&path, contents).expect("write fixture");
        path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
