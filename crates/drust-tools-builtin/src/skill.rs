//! `skill`: discover and read the skills installed in the workspace.
//!
//! The tool layer cannot see the data directory, so skills are found at
//! cwd-relative conventions: `<cwd>/.drust/skills/<name>/SKILL.md`, with
//! `<cwd>/skills/<name>/SKILL.md` as a fallback for repositories that keep them
//! at the top level.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tokio::fs;

use crate::guard::guard;
use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// Name of the file that defines a skill.
const SKILL_FILE: &str = "SKILL.md";
/// Preferred skill root, relative to the session cwd.
const PRIMARY_DIR: &str = ".drust/skills";
/// Fallback skill root, relative to the session cwd.
const FALLBACK_DIR: &str = "skills";
/// Longest skill file returned in full; longer files are cut with a note.
const MAX_SKILL_BYTES: usize = 64 * 1024;

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(message.into())
}

/// A skill name is one directory name: no separators and no traversal.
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

/// The first non-empty line, without leading `#` markers.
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

/// Keep the head and the tail; a skill rarely exceeds the limit.
fn truncate(text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    // The head usually holds the title and setup; the tail holds the details.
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

/// Every installed skill, keyed by name. The primary root wins on a collision.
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
            match fs::metadata(&skill_file).await {
                Ok(metadata) if metadata.is_file() => {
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

fn skill_path(cwd: &Path, relative: &str, name: &str) -> PathBuf {
    cwd.join(relative).join(name).join(SKILL_FILE)
}

/// List the installed skills or read one of them.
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

#[cfg(test)]
mod tests {
    use super::*;
    use drust_tools::Registry;

    fn registry() -> Registry {
        let mut registry = Registry::new();
        crate::register_builtin(&mut registry).unwrap();
        registry
    }

    fn write_skill(root: &Path, name: &str, content: &str) {
        let dir = root.join("skills").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SKILL_FILE), content).unwrap();
    }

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
