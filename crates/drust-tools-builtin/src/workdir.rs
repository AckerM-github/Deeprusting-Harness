//! `working_directory`: resolve and inspect a directory.
//!
//! [`ToolContext::cwd`] is fixed when the turn starts, so this tool cannot and
//! does not change it. It only resolves the requested path against that cwd and
//! reports the absolute directory plus how many entries it holds; other tools
//! keep resolving relative paths against the unchanged session cwd for the rest
//! of the turn.

use serde_json::{json, Value};
use tokio::fs;

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// Resolve a directory and report its absolute path and entry count.
pub struct WorkingDirectory;

#[async_trait::async_trait]
impl Tool for WorkingDirectory {
    fn name(&self) -> &str {
        "working_directory"
    }

    fn description(&self) -> &str {
        "Resolve a directory path and report its absolute path and how many entries \
         it contains. Relative paths resolve against the session working directory. \
         This call does not change the working directory: the session cwd is fixed \
         for the turn, so other tools keep resolving relative paths against it."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Directory to inspect, relative to the session working directory or absolute. Defaults to the session working directory."
                }
            },
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let raw = match args.get("path") {
            None => None,
            Some(Value::String(path)) => Some(path.as_str()),
            Some(_) => return Err(ToolError::InvalidArgs("path must be a string".into())),
        };
        // The session cwd is the default and stays untouched either way.
        let path = match raw {
            Some(raw) => ctx.resolve(raw),
            None => ctx.cwd().to_path_buf(),
        };
        let absolute = std::path::absolute(&path)
            .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;
        let metadata = fs::metadata(&absolute)
            .await
            .map_err(|err| ToolError::NotFound(format!("{}: {err}", absolute.display())))?;
        if !metadata.is_dir() {
            return Err(ToolError::InvalidArgs(format!(
                "{} is not a directory",
                absolute.display()
            )));
        }

        let mut entries = fs::read_dir(&absolute)
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", absolute.display())))?;
        let mut count = 0usize;
        while entries
            .next_entry()
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", absolute.display())))?
            .is_some()
        {
            count += 1;
        }

        Ok(ToolOutcome::ok(format!(
            "working directory: {}\nentries: {count}",
            absolute.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_tools::Registry;

    fn registry() -> Registry {
        let mut registry = Registry::new();
        crate::register_builtin(&mut registry).unwrap();
        registry
    }

    #[tokio::test]
    async fn resolves_a_relative_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub").join("a.txt"), "x").unwrap();
        let ctx = ToolContext::new(dir.path());
        let out = registry()
            .call("working_directory", json!({"path": "sub"}), &ctx)
            .await
            .unwrap();

        let expected = std::path::absolute(dir.path().join("sub")).unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(
            out.content,
            format!("working directory: {}\nentries: 1", expected.display())
        );
        // The call must not move the context other tools resolve against.
        assert_eq!(ctx.cwd(), dir.path());
    }

    #[tokio::test]
    async fn accepts_an_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("only.txt"), "x").unwrap();
        let expected = std::path::absolute(dir.path()).unwrap();
        let out = registry()
            .call(
                "working_directory",
                json!({"path": dir.path().to_string_lossy()}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();

        assert!(!out.is_error, "{}", out.content);
        assert_eq!(
            out.content,
            format!("working directory: {}\nentries: 1", expected.display())
        );
    }

    #[tokio::test]
    async fn defaults_to_the_session_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let expected = std::path::absolute(dir.path()).unwrap();
        let out = registry()
            .call(
                "working_directory",
                json!({}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();

        assert!(!out.is_error, "{}", out.content);
        assert_eq!(
            out.content,
            format!("working directory: {}\nentries: 0", expected.display())
        );
    }

    #[tokio::test]
    async fn missing_directory_is_a_not_found_error() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "working_directory",
                json!({"path": "does-not-exist"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::NotFound(_))));
    }

    #[tokio::test]
    async fn a_file_is_not_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file.txt"), "x").unwrap();
        let out = registry()
            .call(
                "working_directory",
                json!({"path": "file.txt"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
    }
}
