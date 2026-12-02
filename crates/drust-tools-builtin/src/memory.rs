//! `memory`: read and append the workspace memory file.
//!
//! The tool layer cannot see the data directory, so memory lives at a
//! cwd-relative path: `<cwd>/.drust/MEMORY.md`. Appending creates the file and
//! its parent directory on first use.

use std::io::ErrorKind;

use serde_json::{json, Value};
use tokio::fs;
use tokio::io::AsyncWriteExt;

use crate::guard::guard;
use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// Directory holding workspace-local drust state.
const MEMORY_DIR: &str = ".drust";
/// File remembering durable facts between turns.
const MEMORY_FILE: &str = "MEMORY.md";

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(message.into())
}

fn memory_path(ctx: &ToolContext) -> std::path::PathBuf {
    ctx.cwd().join(MEMORY_DIR).join(MEMORY_FILE)
}

async fn read_memory(ctx: &ToolContext) -> Result<ToolOutcome> {
    let path = memory_path(ctx);
    guard(ctx, &path, drust_sandbox::PathAccess::Read)?;
    match fs::read_to_string(&path).await {
        Ok(text) => Ok(ToolOutcome::ok(text)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(ToolOutcome::ok("(memory is empty)")),
        Err(err) => Err(ToolError::Io(format!("{}: {err}", path.display()))),
    }
}

async fn append_memory(ctx: &ToolContext, text: &str) -> Result<ToolOutcome> {
    let path = memory_path(ctx);
    guard(ctx, &path, drust_sandbox::PathAccess::Write)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", parent.display())))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
        .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;
    let mut line = String::with_capacity(text.len() + 1);
    line.push_str(text);
    line.push('\n');
    file.write_all(line.as_bytes())
        .await
        .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;
    file.flush()
        .await
        .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;
    Ok(ToolOutcome::ok(format!(
        "appended {} bytes to .drust/MEMORY.md",
        text.len()
    )))
}

/// Read the workspace memory file or append one line to it.
pub struct Memory;

#[async_trait::async_trait]
impl Tool for Memory {
    fn name(&self) -> &str {
        "memory"
    }

    fn description(&self) -> &str {
        "Read the workspace memory file (.drust/MEMORY.md) or append one line to it. \
         Use append for durable facts worth remembering across turns; the file is \
         created on first append and read returns a note when it is still empty."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["read", "append"],
                    "description": "read the whole memory file, or append one line."
                },
                "text": {
                    "type": "string",
                    "description": "Line to append. Required by append; a newline is added."
                }
            },
            "required": ["action"],
            "additionalProperties": false
        })
    }

    /// Appending mutates the file, so calls must not overlap.
    fn parallel_safe(&self) -> bool {
        false
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("action must be a string: read or append"))?;
        match action {
            "read" => read_memory(ctx).await,
            "append" => {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("text must be a string"))?;
                if text.is_empty() {
                    return Err(invalid("text must not be empty"));
                }
                append_memory(ctx, text).await
            }
            other => Err(invalid(format!(
                "unknown action {other:?}; use read or append"
            ))),
        }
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
    async fn read_without_a_file_says_memory_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "memory",
                json!({"action": "read"}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert_eq!(out.content, "(memory is empty)");
    }

    #[tokio::test]
    async fn append_then_read_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let out = registry()
            .call(
                "memory",
                json!({"action": "append", "text": "remember alpha"}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "appended 14 bytes to .drust/MEMORY.md");
        assert!(dir.path().join(".drust/MEMORY.md").is_file());

        let read = registry()
            .call("memory", json!({"action": "read"}), &ctx)
            .await
            .unwrap();
        assert_eq!(read.content, "remember alpha\n");
    }

    #[tokio::test]
    async fn appends_keep_earlier_lines() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let registry = registry();
        registry
            .call("memory", json!({"action": "append", "text": "first"}), &ctx)
            .await
            .unwrap();
        registry
            .call(
                "memory",
                json!({"action": "append", "text": "second"}),
                &ctx,
            )
            .await
            .unwrap();
        let read = registry
            .call("memory", json!({"action": "read"}), &ctx)
            .await
            .unwrap();
        assert_eq!(read.content, "first\nsecond\n");
    }

    #[tokio::test]
    async fn empty_text_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "memory",
                json!({"action": "append", "text": ""}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
        assert!(!dir.path().join(".drust/MEMORY.md").exists());
    }

    #[tokio::test]
    async fn missing_text_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "memory",
                json!({"action": "append"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
    }

    /// A sandbox that refuses everything, to prove the append guard is consulted.
    struct DenyAll;

    impl drust_sandbox::Sandbox for DenyAll {
        fn name(&self) -> &'static str {
            "deny-all"
        }

        fn mode(&self) -> drust_sandbox::SandboxMode {
            drust_sandbox::SandboxMode::ReadOnly
        }

        fn check_path(
            &self,
            path: &std::path::Path,
            access: drust_sandbox::PathAccess,
        ) -> std::result::Result<(), drust_sandbox::SandboxError> {
            Err(drust_sandbox::SandboxError::denied(
                path,
                access,
                "denied by test sandbox",
            ))
        }

        fn run(
            &self,
            _spec: &drust_sandbox::CommandSpec,
        ) -> std::result::Result<drust_sandbox::CommandOutput, drust_sandbox::SandboxError>
        {
            Err(drust_sandbox::SandboxError::denied(
                std::path::Path::new("."),
                drust_sandbox::PathAccess::Execute,
                "denied by test sandbox",
            ))
        }
    }

    #[tokio::test]
    async fn a_sandbox_denial_stops_an_append_before_it_happens() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path()).with_sandbox(std::sync::Arc::new(DenyAll));
        let out = registry()
            .call("memory", json!({"action": "append", "text": "nope"}), &ctx)
            .await;
        assert!(matches!(out, Err(ToolError::Denied(_))));
        assert!(!dir.path().join(".drust/MEMORY.md").exists());
    }

    #[tokio::test]
    async fn a_sandbox_denial_stops_a_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".drust")).unwrap();
        std::fs::write(dir.path().join(".drust/MEMORY.md"), "secret").unwrap();
        let ctx = ToolContext::new(dir.path()).with_sandbox(std::sync::Arc::new(DenyAll));
        let out = registry()
            .call("memory", json!({"action": "read"}), &ctx)
            .await;
        assert!(matches!(out, Err(ToolError::Denied(_))));
    }

    #[tokio::test]
    async fn unknown_action_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "memory",
                json!({"action": "wipe"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
    }
}
