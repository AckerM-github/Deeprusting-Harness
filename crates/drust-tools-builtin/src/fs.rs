//! 文件工具：read_file / write_file / edit_file / list_dir。
//!
//! 所有路径都先按会话 cwd 解析，再统一过沙箱裁决（guard），最后才动文件系统；
//! 本模块不负责目录递归遍历，也不做二进制文件读写。
//! 关键不变量：失败时（参数错误、沙箱拒绝、找不到、非 UTF-8）绝不写回文件；
//! edit_file 只改命中的字节区间，未改动部分的换行风格（含 CRLF）原样保留。

use serde_json::Value;
use tokio::fs;
use tokio::io::AsyncWriteExt;

use crate::guard::guard;
use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

// 单次读取/编辑的字节上限 16 MiB：超过就不读，避免把整个大文件塞进上下文。
const MAX_READ_BYTES: u64 = 16 * 1024 * 1024;
// 未给 limit 时默认返回的行数，与模型“首屏”阅读习惯对齐。
const DEFAULT_LINES: usize = 2000;

// 只接受字符串形式的 path；形状不对属于参数错误而不是文件不存在。
fn path_arg(args: &Value) -> Result<String> {
    args.get("path")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ToolError::InvalidArgs("path must be a string".into()))
}

// 截断提示附在正文末尾，模型据此决定是否继续用 offset/limit 翻页。
fn truncation_note(lines: usize, total: usize) -> String {
    format!("\n\n[showing {lines} of {total} lines; pass offset and limit to read more]")
}

/// 字节偏移所在的行号（从 1 起算）。
fn line_number(text: &str, offset: usize) -> usize {
    let offset = offset.min(text.len());
    text.as_bytes()[..offset]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        + 1
}

/// 把第 `start` 行到第 `end` 行（含端点，1 起）按行号排版。
///
/// 供模型在失败回显与成功回执里核对改动位置；越界的范围返回空串。
fn numbered_lines(lines: &[&str], start: usize, end: usize) -> String {
    let start = start.max(1);
    let end = end.min(lines.len());
    if start > end {
        return String::new();
    }
    let mut out = String::new();
    for (index, line) in lines[start - 1..end].iter().enumerate() {
        out.push_str(&format!("{:>6}\t{}\n", start + index, line));
    }
    out
}

/// 读取 UTF-8 文本文件的工具，可按 offset/limit 分页。
///
/// # Errors
/// 文件不存在返回 `ToolError::NotFound`；读取失败返回 `ToolError::Io`；
/// 沙箱拒绝返回 `ToolError::Denied`。超过读取上限、路径是目录、offset 越界
/// 都以工具错误文本返回，不中断 turn。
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
        // 先看元数据：目录与超大文件都以“工具错误文本”返回，让模型读到建议。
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

/// 写入（创建或整体覆盖）UTF-8 文本文件的工具，会自动创建父目录。
///
/// # Errors
/// 父目录创建或写入失败返回 `ToolError::Io`；沙箱拒绝返回 `ToolError::Denied`。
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
        // 覆盖写同一路径无法安全并发，串行执行才能保证“最后一次写入”含义明确。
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

/// 在 UTF-8 文本文件中替换一段精确文本。
///
/// 只有 `old` 恰好命中一次（或显式传入 `replace_all: true`）时才写回；
/// 替换直接在原始字符串的字节上进行，未改动部分的换行风格（含 CRLF）原样保留。
pub struct EditFile;

#[async_trait::async_trait]
impl Tool for EditFile {
    fn name(&self) -> &str {
        "edit_file"
    }

    fn description(&self) -> &str {
        "Replace an exact string in a UTF-8 text file. The old text must appear \
         exactly once unless replace_all is true; read the file first to copy it exactly."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path, relative to the workspace or absolute."},
                "old": {"type": "string", "minLength": 1, "description": "Exact text to replace. It must match exactly once unless replace_all is true."},
                "new": {"type": "string", "description": "Replacement text. May be empty to delete the match."},
                "replace_all": {"type": "boolean", "description": "Replace every occurrence instead of requiring a unique match."}
            },
            "required": ["path", "old", "new"],
            "additionalProperties": false
        })
    }

    fn parallel_safe(&self) -> bool {
        // 同一个文件的读-改-写不能并发，否则会互相覆盖。
        false
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let path = ctx.resolve(&path_arg(&args)?);
        let old = args
            .get("old")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("old must be a string".into()))?;
        if old.is_empty() {
            return Err(ToolError::InvalidArgs("old text must not be empty".into()));
        }
        let new = args
            .get("new")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("new must be a string".into()))?;
        let replace_all = match args.get("replace_all") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or_else(|| ToolError::InvalidArgs("replace_all must be a boolean".into()))?,
        };

        guard(ctx, &path, drust_sandbox::PathAccess::Write)?;
        let metadata = fs::metadata(&path)
            .await
            .map_err(|err| ToolError::NotFound(format!("{}: {err}", path.display())))?;
        if metadata.is_dir() {
            return Ok(ToolOutcome::error(format!(
                "{} is a directory; use list_dir",
                path.display()
            )));
        }
        if metadata.len() > MAX_READ_BYTES {
            return Ok(ToolOutcome::error(format!(
                "file is {} bytes, larger than the {MAX_READ_BYTES} byte read limit",
                metadata.len()
            )));
        }
        let bytes = fs::read(&path)
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;
        let text = String::from_utf8(bytes).map_err(|err| {
            ToolError::Io(format!("{} is not valid UTF-8 text: {err}", path.display()))
        })?;

        // 普通子串匹配，非重叠统计；偏移量用于回显行号与写回定位。
        let offsets: Vec<usize> = text.match_indices(old).map(|(at, _)| at).collect();
        let count = offsets.len();
        if count == 0 {
            return Err(ToolError::InvalidArgs(format!(
                "the old text was not found in {}\n\
                 hint: use read_file to confirm the current contents",
                path.display()
            )));
        }
        if count > 1 && !replace_all {
            let first = offsets[0];
            let first_line = line_number(&text, first);
            let last_line = line_number(&text, first + old.len() - 1);
            let lines: Vec<&str> = text.lines().collect();
            // 第一处命中前后各 1 行，最多 5 行。
            let start = first_line.saturating_sub(1).max(1);
            let end = (last_line + 1).min(lines.len()).min(start + 4);
            return Err(ToolError::InvalidArgs(format!(
                "the old text matches {count} places in {}; pass replace_all:true or include more surrounding lines\n\
                 first match at line {first_line}:\n{}",
                path.display(),
                numbered_lines(&lines, start, end)
            )));
        }

        let updated = if replace_all {
            text.replace(old, new)
        } else {
            text.replacen(old, new, 1)
        };
        fs::write(&path, updated.as_bytes())
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;

        // 改动处起始行附近的 2–3 行，方便模型确认落点。
        let changed_line = line_number(&text, offsets[0]);
        let lines: Vec<&str> = updated.lines().collect();
        let start = changed_line.saturating_sub(1).max(1);
        let end = (changed_line + 1).min(lines.len());
        Ok(ToolOutcome::ok(format!(
            "edited {}: replaced {count} occurrence(s)\n{}",
            path.display(),
            numbered_lines(&lines, start, end)
        )))
    }
}

/// 列出目录条目（不递归）的工具；子目录名带 `/` 后缀以区别于文件。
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

// 测试覆盖分页读取、写入后回读、编辑的唯一/歧义/全量替换、沙箱拦截与注册表属性。
#[cfg(test)]
mod tests {
    use super::*;
    use drust_tools::Registry;

    // 通过完整注册表调用，顺带验证工具名与注册路径。
    fn registry() -> Registry {
        let mut registry = Registry::new();
        crate::register_builtin(&mut registry).unwrap();
        registry
    }

    // 写文件会建父目录，回读内容带行号。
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

    // offset/limit 生效，并在末尾给出截断提示。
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
        // 文件不存在让调用失败，loop 会把它转成工具错误消息而不是中断 turn。
        assert!(matches!(out, Err(ToolError::NotFound(_))));
    }

    /// 拒绝一切访问的测试沙箱：证明工具在动手前确实先问过沙箱。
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

    // 读取在打开文件之前就被沙箱拦下。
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

    // 写入被拒后磁盘上不能留下任何新文件。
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

    // 目录以 `/` 结尾，普通文件不带后缀。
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

    // 唯一命中：替换成功，回执里带改动后的行号。
    #[tokio::test]
    async fn edit_replaces_a_unique_occurrence() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();
        let out = registry()
            .call(
                "edit_file",
                serde_json::json!({"path": "note.txt", "old": "beta", "new": "BETA"}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(
            out.content.contains("replaced 1 occurrence(s)"),
            "{}",
            out.content
        );
        assert!(out.content.contains("2\tBETA"), "{}", out.content);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "alpha\nBETA\ngamma\n"
        );
    }

    // 找不到原文是参数错误，并提示先 read_file 核对内容。
    #[tokio::test]
    async fn edit_reports_a_missing_old_text() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "alpha\n").unwrap();
        let out = registry()
            .call(
                "edit_file",
                serde_json::json!({"path": "note.txt", "old": "absent", "new": "x"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        match out {
            Err(ToolError::InvalidArgs(message)) => {
                assert!(
                    message.contains("the old text was not found in"),
                    "{message}"
                );
                assert!(message.contains("read_file"), "{message}");
            }
            other => panic!("expected InvalidArgs, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "alpha\n");
    }

    // 多处命中给出条数、行号与上下文，且不动文件。
    #[tokio::test]
    async fn edit_reports_ambiguity_with_context() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "one\ndup\ndup\nend\n").unwrap();
        let out = registry()
            .call(
                "edit_file",
                serde_json::json!({"path": "note.txt", "old": "dup", "new": "DUP"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        match out {
            Err(ToolError::InvalidArgs(message)) => {
                assert!(message.contains("matches 2 places"), "{message}");
                assert!(message.contains("replace_all:true"), "{message}");
                assert!(message.contains("first match at line 2"), "{message}");
                assert!(message.contains("1\tone"), "{message}");
                assert!(message.contains("2\tdup"), "{message}");
                assert!(message.contains("3\tdup"), "{message}");
            }
            other => panic!("expected InvalidArgs, got {other:?}"),
        }
        // 失败时不得改动文件。
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "one\ndup\ndup\nend\n"
        );
    }

    // replace_all 才替换全部命中。
    #[tokio::test]
    async fn edit_replaces_all_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "dup\nx\ndup\n").unwrap();
        let out = registry()
            .call(
                "edit_file",
                serde_json::json!({
                    "path": "note.txt",
                    "old": "dup",
                    "new": "DUP",
                    "replace_all": true
                }),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(
            out.content.contains("replaced 2 occurrence(s)"),
            "{}",
            out.content
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "DUP\nx\nDUP\n");
    }

    // 空 old 直接拒绝，避免把空串插进文件任意位置。
    #[tokio::test]
    async fn edit_rejects_an_empty_old_text() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("note.txt"), "alpha\n").unwrap();
        let out = registry()
            .call(
                "edit_file",
                serde_json::json!({"path": "note.txt", "old": "", "new": "x"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        match out {
            Err(ToolError::InvalidArgs(message)) => {
                assert_eq!(message, "old text must not be empty");
            }
            other => panic!("expected InvalidArgs, got {other:?}"),
        }
    }

    // CRLF 文件编辑后逐字节比较，未改动行必须仍是 CRLF。
    #[tokio::test]
    async fn edit_preserves_crlf_line_endings() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("win.txt");
        std::fs::write(&file, b"alpha\r\nbeta\r\ngamma\r\n").unwrap();
        let out = registry()
            .call(
                "edit_file",
                serde_json::json!({"path": "win.txt", "old": "beta", "new": "BETA"}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        // 逐字节比较，未改动的行必须仍是 CRLF。
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"alpha\r\nBETA\r\ngamma\r\n".to_vec()
        );
    }

    // 编辑同样在写回前过沙箱；被拒时原文件不变。
    #[tokio::test]
    async fn a_sandbox_denial_stops_an_edit_before_it_happens() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "alpha\n").unwrap();
        let ctx = ToolContext::new(dir.path()).with_sandbox(std::sync::Arc::new(DenyAll));
        let out = registry()
            .call(
                "edit_file",
                serde_json::json!({"path": "note.txt", "old": "alpha", "new": "beta"}),
                &ctx,
            )
            .await;
        assert!(matches!(out, Err(ToolError::Denied(_))));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "alpha\n");
    }

    // 非 UTF-8 是 Io 错误，不做有损解码写入。
    #[tokio::test]
    async fn edit_rejects_a_non_utf8_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bin.dat"), [0xff_u8, 0xfe, 0x00]).unwrap();
        let out = registry()
            .call(
                "edit_file",
                serde_json::json!({"path": "bin.dat", "old": "x", "new": "y"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        match out {
            Err(ToolError::Io(message)) => assert!(message.contains("UTF-8"), "{message}"),
            other => panic!("expected Io error, got {other:?}"),
        }
    }

    // 同一文件的读-改-写不能并发。
    #[test]
    fn edit_file_is_not_parallel_safe() {
        assert!(!registry().parallel_safe("edit_file"));
    }

    // schema 封闭对象并强制 path/old/new 三字段。
    #[test]
    fn edit_file_schema_is_closed() {
        let registry = registry();
        let spec = registry
            .specs()
            .into_iter()
            .find(|spec| spec.name == "edit_file")
            .expect("edit_file is registered");
        assert_eq!(
            spec.schema["additionalProperties"],
            serde_json::json!(false)
        );
        assert_eq!(
            spec.schema["required"],
            serde_json::json!(["path", "old", "new"])
        );
    }
}
