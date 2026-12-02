//! The tools every session starts with: file access, a shell, todos,
//! deliverables, directory inspection, skills, and memory.

mod fs;
mod guard;
mod jobs;
mod memory;
mod present;
mod shell;
mod skill;
mod todo;
mod workdir;

pub use fs::{ListDir, ReadFile, WriteFile};
pub use jobs::Jobs;
pub use memory::Memory;
pub use present::Present;
pub use shell::Shell;
pub use skill::Skill;
pub use todo::TodoWrite;
pub use workdir::WorkingDirectory;

use std::sync::Arc;

use drust_tools::{Registry, Result, Tool};

/// Register the default tool set.
pub fn register_builtin(registry: &mut Registry) -> Result<()> {
    registry.register_all([
        Arc::new(ReadFile) as Arc<dyn Tool>,
        Arc::new(WriteFile),
        Arc::new(ListDir),
        Arc::new(Shell),
        Arc::new(TodoWrite),
        Arc::new(Present),
        Arc::new(WorkingDirectory),
        Arc::new(Skill),
        Arc::new(Memory),
        Arc::new(Jobs),
    ])
}

/// A registry holding the default tool set.
pub fn builtin_registry() -> Result<Registry> {
    let mut registry = Registry::new();
    register_builtin(&mut registry)?;
    Ok(registry)
}

#[cfg(test)]
mod tests {
    #[test]
    fn registers_the_default_tool_set() {
        let registry = super::builtin_registry().unwrap();
        assert_eq!(
            registry.names(),
            [
                "jobs",
                "list_dir",
                "memory",
                "present",
                "read_file",
                "shell",
                "skill",
                "todo_write",
                "working_directory",
                "write_file",
            ]
        );
        assert_eq!(registry.specs().len(), 10);
    }
}
