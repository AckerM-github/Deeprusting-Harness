//! The tools every session starts with: file access and a shell.

mod fs;
mod shell;

pub use fs::{ListDir, ReadFile, WriteFile};
pub use shell::Shell;

use std::sync::Arc;

use drust_tools::{Registry, Result, Tool};

/// Register the default tool set.
pub fn register_builtin(registry: &mut Registry) -> Result<()> {
    registry.register_all([
        Arc::new(ReadFile) as Arc<dyn Tool>,
        Arc::new(WriteFile),
        Arc::new(ListDir),
        Arc::new(Shell),
    ])
}

/// A registry holding the default tool set.
pub fn builtin_registry() -> Result<Registry> {
    let mut registry = Registry::new();
    register_builtin(&mut registry)?;
    Ok(registry)
}
