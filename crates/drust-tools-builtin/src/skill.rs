//! `skill`：发现并读取工作区里安装的 skill。
//!
//! 工具层拿不到数据目录，因此按相对 cwd 的约定查找：
//! `<cwd>/.drust/skills/<name>/SKILL.md`，并以 `<cwd>/skills/<name>/SKILL.md`
//! 作为回退，兼容把 skill 放在仓库顶层的写法。
//! 关键不变量：skill 名必须是单段目录名（禁止分隔符与 `..`，防目录穿越）；
//! 同名冲突时首选根目录胜出；超长文件截断但保留头尾。

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tokio::fs;

use crate::guard::guard;
use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// 定义一个 skill 的文件名；每个 skill 是一个含该文件的目录。
const SKILL_FILE: &str = "SKILL.md";
/// 首选的 skill 根目录（相对会话 cwd）。
const PRIMARY_DIR: &str = ".drust/skills";
/// 回退的 skill 根目录（相对会话 cwd）。
const FALLBACK_DIR: &str = "skills";
/// 完整返回的 skill 文件字节上限；更长的文件截断并附说明。
const MAX_SKILL_BYTES: usize = 64 * 1024;

// 统一的参数错误构造：保持文案一致。
fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(message.into())
}

/// skill 名必须是一个目录名：非空、≤64 字节、字母数字开头，
/// 且只含 ASCII 字母数字、`-`、`_`、`.`（因此不含路径分隔符，杜绝目录穿越）。
fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// 取第一条非空行作为一句话描述，并去掉行首的 `#` 标记；全空时给占位文案。
fn first_line(text: &str) -> String {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let description = trimmed.trim_start_matches('#').trim();
        if description.is_empty() {
            continue;
        }
        return description.to_string();
    }
    "(no description)".to_string()
}

/// 超限时保留头部与尾部：skill 通常不会超过上限，超出基本是复制粘贴了长内容。
fn truncate(text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    // 头部通常是标题与准备说明，尾部才是细节，因此两端都留。
    let head_budget = limit / 8;
    let mut head_end = head_budget;
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - (limit - head_budget);
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!(
        "{}\n\n[... {} bytes truncated ...]\n\n{}",
        &text[..head_end],
        tail_start - head_end,
        &text[tail_start..]
    )
}

/// 收集所有已安装 skill（名字 → SKILL.md 路径）；同名时首选根目录胜出。
async fn collect_skills(ctx: &ToolContext) -> Result<BTreeMap<String, PathBuf>> {
    let mut found = BTreeMap::new();
    for relative in [PRIMARY_DIR, FALLBACK_DIR] {
        let dir = ctx.cwd().join(relative);
        guard(ctx, &dir, drust_sandbox::PathAccess::Read)?;
        let mut entries = match fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(ToolError::Io(format!("{}: {err}", dir.display()))),
        };
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", dir.display())))?
        {
            let file_type = entry
                .file_type()
                .await
                .map_err(|err| ToolError::Io(format!("{}: {err}", entry.path().display())))?;
            if !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if !valid_skill_name(&name) {
                continue;
            }
            let skill_file = entry.path().join(SKILL_FILE);
            // 缺省的根目录直接跳过，不当作错误：两种约定不必同时存在。
            match fs::metadata(&skill_file).await {
                Ok(metadata) if metadata.is_file() => {
                    // or_insert 而不是 insert：先扫到的主目录优先，后扫的回退目录不覆盖。
                    found.entry(name).or_insert(skill_file);
                }
                Ok(_) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(ToolError::Io(format!("{}: {err}", skill_file.display()))),
            }
        }
    }
    Ok(found)
}

// 列出所有 skill：每个先过沙箱，再读文件首行作为描述。
async fn list_skills(ctx: &ToolContext) -> Result<ToolOutcome> {
    let skills = collect_skills(ctx).await?;
    if skills.is_empty() {
        return Ok(ToolOutcome::ok("(no skills installed)"));
    }
    let mut lines = Vec::with_capacity(skills.len());
    for (name, path) in skills {
        guard(ctx, &path, drust_sandbox::PathAccess::Read)?;
        let text = fs::read_to_string(&path)
            .await
            .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;
        lines.push(format!("{name} — {}", first_line(&text)));
    }
    Ok(ToolOutcome::ok(lines.join("\n")))
}

// 读取一个 skill 的完整内容；先首选根目录、再回退根目录，都找不到才 NotFound。
async fn read_skill(ctx: &ToolContext, name: Option<&str>) -> Result<ToolOutcome> {
    let name = name.ok_or_else(|| invalid("name is required when action is \"read\""))?;
    if !valid_skill_name(name) {
        return Err(invalid(format!("invalid skill name {name:?}")));
    }
    for relative in [PRIMARY_DIR, FALLBACK_DIR] {
        let path = skill_path(ctx.cwd(), relative, name);
        guard(ctx, &path, drust_sandbox::PathAccess::Read)?;
        match fs::metadata(&path).await {
            Ok(metadata) if metadata.is_file() => {
                let text = fs::read_to_string(&path)
                    .await
                    .map_err(|err| ToolError::Io(format!("{}: {err}", path.display())))?;
                return Ok(ToolOutcome::ok(truncate(text, MAX_SKILL_BYTES)));
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(ToolError::Io(format!("{}: {err}", path.display()))),
        }
    }
    Err(ToolError::NotFound(format!(
        "skill {name:?} not found under .drust/skills or skills"
    )))
}

// 拼出某个 skill 的 SKILL.md 路径；name 已由 valid_skill_name 保证是单段目录名。
fn skill_path(cwd: &Path, relative: &str, name: &str) -> PathBuf {
    cwd.join(relative).join(name).join(SKILL_FILE)
}

/// 列出已安装 skill 或读取其中之一的工具。
pub struct Skill;

#[async_trait::async_trait]
impl Tool for Skill {
    fn name(&self) -> &str {
        "skill"
    }

    fn description(&self) -> &str {
        "List the skills installed in the workspace or read one. Skills live in \
         .drust/skills/<name>/SKILL.md (with skills/<name>/SKILL.md as a fallback). \
         Use list first to see what is available, then read to load the full \
         instructions of one skill."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "read"],
                    "description": "list skill names with their first-line description, or read one skill file."
                },
                "name": {
                    "type": "string",
                    "description": "Skill directory name. Required by read; ignored by list."
                }
            },
            "required": ["action"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("action must be a string: list or read"))?;
        match action {
            "list" => list_skills(ctx).await,
            "read" => {
                let name = match args.get("name") {
                    None => None,
                    Some(Value::String(name)) => Some(name.as_str()),
                    Some(_) => return Err(invalid("name must be a string")),
                };
                read_skill(ctx, name).await
            }
            other => Err(invalid(format!(
                "unknown action {other:?}; use list or read"
            ))),
        }
    }
}

// 测试覆盖两个根目录的发现、回读、名字校验、未命中与截断。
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

    // 在给定根目录下按 skills/<name>/SKILL.md 的约定造一个测试 skill。
    fn write_skill(root: &Path, name: &str, content: &str) {
        let dir = root.join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SKILL_FILE), content).unwrap();
    }

    // 两个根目录都能发现，结果按名字排序（BTreeMap）。
    #[tokio::test]
    async fn lists_skills_from_both_locations() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join(".drust");
        write_skill(&primary, "beta", "# Beta skill\nbody\n");
        write_skill(dir.path(), "alpha", "# Alpha skill\nbody\n");
        let ctx = ToolContext::new(dir.path());

        let out = registry()
            .call("skill", json!({"action": "list"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "alpha — Alpha skill\nbeta — Beta skill");
    }

    // 一个都没有时给出明确空态文案。
    #[tokio::test]
    async fn list_without_skills_says_none_are_installed() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "skill",
                json!({"action": "list"}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert_eq!(out.content, "(no skills installed)");
    }

    // read 返回文件的原始全文（不截断、不加行号）。
    #[tokio::test]
    async fn read_returns_the_whole_skill_file() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(dir.path(), "alpha", "# Alpha skill\nDo the thing.\n");
        let out = registry()
            .call(
                "skill",
                json!({"action": "read", "name": "alpha"}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "# Alpha skill\nDo the thing.\n");
    }

    // 首选目录没有时回退到仓库 skills/ 目录。
    #[tokio::test]
    async fn read_falls_back_to_the_repository_skills_dir() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(dir.path(), "alpha", "# Alpha\n");
        let out = registry()
            .call(
                "skill",
                json!({"action": "read", "name": "alpha"}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(out.content.contains("Alpha"));
    }

    // read 缺 name 是参数错误。
    #[tokio::test]
    async fn read_requires_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "skill",
                json!({"action": "read"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
    }

    // 带路径分隔符的名字直接拒绝，防目录穿越。
    #[tokio::test]
    async fn read_rejects_a_name_with_path_separators() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "skill",
                json!({"action": "read", "name": "../escape"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
    }

    // 名字合法但两个根目录都没有时是 NotFound。
    #[tokio::test]
    async fn read_missing_skill_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "skill",
                json!({"action": "read", "name": "absent"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::NotFound(_))));
    }

    // 未知 action 是参数错误。
    #[tokio::test]
    async fn unknown_action_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "skill",
                json!({"action": "delete"}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
    }

    // 超过 64 KiB 的 skill 会被截断，并带 truncation 说明。
    #[tokio::test]
    async fn a_long_skill_file_is_truncated_with_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let content = format!("# Long\n{}", "x".repeat(70_000));
        write_skill(dir.path(), "long", &content);
        let out = registry()
            .call(
                "skill",
                json!({"action": "read", "name": "long"}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.len() < content.len());
        assert!(out.content.contains("bytes truncated"));
    }

    // 名字规则：允许字母数字开头与 -、_、.，拒绝空串、..、嵌套路径。
    #[test]
    fn a_skill_name_has_to_be_a_plain_directory_name() {
        assert!(valid_skill_name("office-docx"));
        assert!(valid_skill_name("a_b.c"));
        assert!(!valid_skill_name(""));
        assert!(!valid_skill_name("../escape"));
        assert!(!valid_skill_name("nested/name"));
        assert!(!valid_skill_name(".."));
    }
}
