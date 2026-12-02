//! `present`: hand finished files to the user.
//!
//! The tool never touches the filesystem. A path only has to be a non-empty
//! string; whether it exists is for the user (or a later read) to judge. The
//! list travels to the session log as a `deliverable.presented` effect.

use serde_json::{json, Map, Value};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// Most files one call may present.
const MAX_FILES: usize = 8;

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(message.into())
}

fn parse_files(args: &Value) -> Result<Vec<Value>> {
    let items = args
        .get("files")
        .ok_or_else(|| invalid("files is required"))?
        .as_array()
        .ok_or_else(|| invalid("files must be an array"))?;
    if items.len() > MAX_FILES {
        return Err(invalid(format!(
            "files has {} items; at most {MAX_FILES} are allowed",
            items.len()
        )));
    }

    let mut files = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let item = item
            .as_object()
            .ok_or_else(|| invalid(format!("files[{index}] must be an object")))?;
        let path = item
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid(format!("files[{index}].path must be a string")))?;
        if path.trim().is_empty() {
            return Err(invalid(format!("files[{index}].path must not be empty")));
        }

        let mut entry = Map::new();
        entry.insert("path".to_string(), json!(path));
        match item.get("description") {
            None => {}
            Some(Value::String(description)) => {
                entry.insert("description".to_string(), json!(description));
            }
            Some(_) => {
                return Err(invalid(format!(
                    "files[{index}].description must be a string"
                )));
            }
        }
        files.push(Value::Object(entry));
    }
    Ok(files)
}

/// Hand files to the user as deliverables.
pub struct Present;

#[async_trait::async_trait]
impl Tool for Present {
    fn name(&self) -> &str {
        "present"
    }

    fn description(&self) -> &str {
        "Hand finished files to the user as deliverables. The tool does not read or \
         write them; each path only has to be non-empty. At most 8 files per call. \
         Use it when the user should open a file outside the chat."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "files": {
                    "type": "array",
                    "maxItems": MAX_FILES,
                    "description": "Files to hand to the user.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {
                                "type": "string",
                                "description": "Path of an existing file, relative to the workspace or absolute."
                            },
                            "description": {
                                "type": "string",
                                "description": "Optional one-line caption."
                            }
                        },
                        "required": ["path"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["files"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
        let files = parse_files(&args)?;
        let text = format!("已交付 {} 个文件", files.len());
        Ok(ToolOutcome::ok(text).with_effect("deliverable.presented", json!({"files": files})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_tools::{Registry, ToolEffect};

    fn registry() -> Registry {
        let mut registry = Registry::new();
        crate::register_builtin(&mut registry).unwrap();
        registry
    }

    #[tokio::test]
    async fn presents_files_and_a_deliverable_effect() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "present",
                json!({"files": [
                    {"path": "out/chart.png", "description": "revenue chart"},
                    {"path": "report.md"}
                ]}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();

        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "已交付 2 个文件");
        assert_eq!(
            out.effects,
            vec![ToolEffect::new(
                "deliverable.presented",
                json!({"files": [
                    {"path": "out/chart.png", "description": "revenue chart"},
                    {"path": "report.md"}
                ]})
            )]
        );
        // An omitted description must stay absent (the event schema has
        // deny_unknown_fields and treats the key as optional).
        assert!(out.effects[0].data["files"][1].get("description").is_none());
    }

    #[tokio::test]
    async fn accepts_eight_files() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<Value> = (0..MAX_FILES)
            .map(|index| json!({"path": format!("file-{index}.txt")}))
            .collect();
        let out = registry()
            .call(
                "present",
                json!({"files": files}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "已交付 8 个文件");
    }

    #[tokio::test]
    async fn rejects_more_than_eight_files() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<Value> = (0..=MAX_FILES)
            .map(|index| json!({"path": format!("file-{index}.txt")}))
            .collect();
        let out = registry()
            .call(
                "present",
                json!({"files": files}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
    }

    #[tokio::test]
    async fn rejects_an_empty_path() {
        let dir = tempfile::tempdir().unwrap();
        for path in ["", "   "] {
            let out = registry()
                .call(
                    "present",
                    json!({"files": [{"path": path}]}),
                    &ToolContext::new(dir.path()),
                )
                .await;
            assert!(
                matches!(out, Err(ToolError::InvalidArgs(_))),
                "path {path:?}"
            );
        }
    }

    #[test]
    fn schema_caps_the_file_list() {
        let schema = Present.schema();
        assert_eq!(schema["properties"]["files"]["maxItems"], json!(MAX_FILES));
        assert_eq!(
            schema["properties"]["files"]["items"]["required"],
            json!(["path"])
        );
    }
}
