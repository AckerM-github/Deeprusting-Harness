//! `memory`：读取或追加工作区记忆文件。
//!
//! 工具层拿不到数据目录，因此记忆放在相对 cwd 的路径：`<cwd>/.drust/MEMORY.md`。
//! 首次追加会自动创建文件及其父目录。
//! 关键不变量：只追加不覆盖（保留历史行），每条追加自动补一个换行；
//! 读不到文件不算错误，返回“(memory is empty)”提示。

use std::io::ErrorKind;

use serde_json::{json, Value};
use tokio::fs;
use tokio::io::AsyncWriteExt;

use crate::guard::guard;
use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// 存放工作区级 drust 状态的目录名（相对会话 cwd）。
const MEMORY_DIR: &str = ".drust";
/// 跨 turn 记住持久事实的文件名；内容为纯文本，一行一条。
const MEMORY_FILE: &str = "MEMORY.md";

// 统一的参数错误构造：保持文案一致。
fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(message.into())
}

// 记忆路径固定挂在会话 cwd 下，不读取任何全局数据目录配置。
fn memory_path(ctx: &ToolContext) -> std::path::PathBuf {
    ctx.cwd().join(MEMORY_DIR).join(MEMORY_FILE)
}

// 读记忆：文件不存在视为空记忆而不是错误，让模型可以放心先读后写。
async fn read_memory(ctx: &ToolContext) -> Result<ToolOutcome> {
    let path = memory_path(ctx);
    guard(ctx, &path, drust_sandbox::PathAccess::Read)?;
    match fs::read_to_string(&path).await {
        Ok(text) => Ok(ToolOutcome::ok(text)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(ToolOutcome::ok("(memory is empty)")),
        Err(err) => Err(ToolError::Io(format!("{}: {err}", path.display()))),
    }
}

// 追加一条记忆：先过沙箱，再建目录、以 append 模式打开，最后补换行写入。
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

/// 读取工作区记忆文件或向其中追加一行的工具。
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

    /// 追加会改写文件，读-追加不能并发，因此本条必须串行。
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

// 测试覆盖空读、追加后回读、多次追加保留历史、非法参数与沙箱拦截。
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

    // 文件不存在时给出空记忆提示，而不是 NotFound。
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

    // 首次追加会创建 .drust/MEMORY.md，回读带自动补的换行。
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

    // 追加是 append 语义，早先的行必须原样保留。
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

    // 空文本拒绝，且不能因此留下空文件。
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

    // append 缺 text 是参数错误。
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

    /// 拒绝一切访问的测试沙箱：证明追加前确实先问过沙箱。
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

    // 追加被沙箱拒绝时磁盘上不能出现记忆文件。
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

    // 读取也要先过沙箱，敏感内容不能绕过裁决。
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

    // 未知 action 是参数错误，不做静默降级。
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
