//! File tools. Every path resolves against the session cwd.

use serde_json::Value;
use tokio::fs;
use tokio::io::AsyncWriteExt;

use crate::guard::guard;
use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

const MAX_READ_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_LINES: usize = 2000;

fn path_arg(args: &Value) -> Result<String> {
    args.get("path")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ToolError::InvalidArgs("path must be a string".into()))
}

fn truncation_note(lines: usize, total: usize) -> String {
    format!("\n\n[showing {lines} of {total} lines; pass offset and limit to read more]")
}

/// Read a UTF-8 text file, optionally a line range.
pub struct ReadFile;

#[async_trait::async_trait]
impl Tool for ReadFile {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "Read a UTF-8 text file from the workspace. Returns line-numbered content. \
         Use offset (1-based) and limit to page through large files."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path, relative to the workspace or absolute."},
                "offset": {"type": "integer", "minimum": 1, "description": "First line to return (1-based)."},
                "limit": {"type": "integer", "minimum": 1, "description": "Maximum lines to return."}
            },
            "required": ["path"]
        })
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let path = ctx.resolve(&path_arg(&args)?);
        guard(ctx, &path, drust_sandbox::PathAccess::Read)?;
        let metadata = fs::metadata(&path)
            .await
            .map_err(|err| ToolError::NotFound(format!("{}: {err}", path.display())))?;
        if metadata.len() > MAX_READ_BYTES {
            return Ok(ToolOutcome::error(format!(
                "file is {} bytes, larger than the {MAX_READ_BYTES} byte read limit",
                metadata.len()
            )));
        }
        if metadata.is_dir() {
            return Ok(ToolOutcome::error(format!(
                "{} is a directory; use list_dir",
                path.display()
            )));
        }

        let text = fs::read_to_string(&path)
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;
        let all: Vec<&str> = text.lines().collect();
        let total = all.len();
        let offset = args
            .get("offset")
            .and_then(Value::as_u64)
            .map(|value| value.max(1) as usize)
            .unwrap_or(1);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|value| value.max(1) as usize)
            .unwrap_or(DEFAULT_LINES);

        if offset > total.max(1) {
            return Ok(ToolOutcome::ok(format!(
                "[file has {total} lines; offset {offset} is past the end]"
            )));
        }

        let start = offset - 1;
        let end = (start + limit).min(total);
        let mut out = String::new();
        for (index, line) in all[start..end].iter().enumerate() {
            out.push_str(&format!("{:>6}\t{}\n", start + index + 1, line));
        }
        if end < total {
            out.push_str(&truncation_note(end - start, total));
        }
        Ok(ToolOutcome::ok(out))
    }
}

/// Write a file, creating parent directories.
pub struct WriteFile;

#[async_trait::async_trait]
impl Tool for WriteFile {
    fn name(&self) -> &str {
        "write_file"
    }

    fn description(&self) -> &str {
        "Create or replace a UTF-8 text file. Parent directories are created. \
         Prefer reading a file before replacing it."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path, relative to the workspace or absolute."},
                "content": {"type": "string", "description": "Full file content."}
            },
            "required": ["path", "content"]
        })
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let path = ctx.resolve(&path_arg(&args)?);
        guard(ctx, &path, drust_sandbox::PathAccess::Write)?;
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("content must be a string".into()))?;

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .await
                    .map_err(|err| ToolError::Io(format!("{}: {err}", parent.display())))?;
            }
        }
        let mut file = fs::File::create(&path)
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;
        file.write_all(content.as_bytes())
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;
        file.flush()
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;

        Ok(ToolOutcome::ok(format!(
            "wrote {} bytes to {}",
            content.len(),
            path.display()
        )))
    }
}

/// List a directory without recursing.
pub struct ListDir;

#[async_trait::async_trait]
impl Tool for ListDir {
    fn name(&self) -> &str {
        "list_dir"
    }

    fn description(&self) -> &str {
        "List the entries of a directory. Directories end with a slash."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Directory path, default is the workspace root."}
            }
        })
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let raw = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let path = ctx.resolve(raw);
        guard(ctx, &path, drust_sandbox::PathAccess::Read)?;
        let mut entries = fs::read_dir(&path)
            .await
            .map_err(|err| ToolError::NotFound(format!("{}: {err}", path.display())))?;

        let mut names = Vec::new();
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|err| ToolError::Io(err.to_string()))?
        {
            let file_type = entry
                .file_type()
                .await
                .map_err(|err| ToolError::Io(err.to_string()))?;
            let name = entry.file_name().to_string_lossy().to_string();
            if file_type.is_dir() {
                names.push(format!("{name}/"));
            } else {
                names.push(name);
            }
        }
        names.sort();
        if names.is_empty() {
            return Ok(ToolOutcome::ok("(empty directory)"));
        }
        Ok(ToolOutcome::ok(names.join("\n")))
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
    async fn write_then_read_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let registry = registry();

        let out = registry
            .call(
                "write_file",
                serde_json::json!({"path": "nested/note.txt", "content": "alpha\nbeta\n"}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);

        let read = registry
            .call(
                "read_file",
                serde_json::json!({"path": "nested/note.txt"}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(read.content.contains("alpha"));
        assert!(read.content.contains("beta"));
        assert!(read.content.contains("1\t"));
    }

    #[tokio::test]
    async fn read_pages_with_offset_and_limit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lines.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        let ctx = ToolContext::new(dir.path());
        let registry = registry();

        let read = registry
            .call(
                "read_file",
                serde_json::json!({"path": "lines.txt", "offset": 2, "limit": 2}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(read.content.contains("two"));
        assert!(read.content.contains("three"));
        assert!(!read.content.contains("one"));
        assert!(read.content.contains("showing 2 of 4 lines"));
    }

    #[tokio::test]
    async fn read_missing_file_is_a_model_visible_error() {
        let dir = tempfile::tempdir().unwrap();
        let registry = registry();
        let out = registry
            .call(
                "read_file",
                serde_json::json!({"path": "absent.txt"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        // Missing files fail the call, which the loop turns into a tool error
        // message rather than aborting the turn.
        assert!(matches!(out, Err(ToolError::NotFound(_))));
    }

    /// A sandbox that refuses everything, to prove the guard is consulted.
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
    async fn a_sandbox_denial_stops_a_read_before_it_happens() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("secret.txt"), "nope").unwrap();
        let ctx = ToolContext::new(dir.path()).with_sandbox(std::sync::Arc::new(DenyAll));
        let out = registry()
            .call("read_file", serde_json::json!({"path": "secret.txt"}), &ctx)
            .await;
        assert!(matches!(out, Err(ToolError::Denied(_))));
    }

    #[tokio::test]
    async fn a_sandbox_denial_stops_a_write_before_it_happens() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path()).with_sandbox(std::sync::Arc::new(DenyAll));
        let out = registry()
            .call(
                "write_file",
                serde_json::json!({"path": "new.txt", "content": "x"}),
                &ctx,
            )
            .await;
        assert!(matches!(out, Err(ToolError::Denied(_))));
        assert!(!dir.path().join("new.txt").exists());
    }

    #[tokio::test]
    async fn list_dir_marks_directories() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("file.txt"), "x").unwrap();
        let registry = registry();
        let out = registry
            .call(
                "list_dir",
                serde_json::json!({}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(out.content.contains("sub/"));
        assert!(out.content.contains("file.txt"));
    }
}
