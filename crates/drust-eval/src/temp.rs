//! Best-effort unique temporary directories.
//!
//! Deliberately dependency-free: the crate must not pull in tempfile just to
//! give every evaluated case its own session directory.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic counter so two temp dirs created in the same instant still differ.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// A directory under the system temp directory, recursively removed on drop.
///
/// The name mixes the process id, the wall-clock time, and a counter, which is
/// unique enough for tests running in parallel under the same account.
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Create a directory named after a tag under std::env::temp_dir().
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

    /// The directory itself.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
