//! `present`：把做好的文件交给用户。
//!
//! 工具完全不碰文件系统：path 只需是非空字符串，文件是否真实存在交给用户
//! （或后续读取）判断。文件清单以 `deliverable.presented` 副作用进入会话日志。
//! 关键不变量：单次最多 MAX_FILES 个文件；省略 description 时不写该键。

use serde_json::{json, Map, Value};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// 单次调用最多能交付的文件数；与 schema 的 `maxItems` 保持一致。
const MAX_FILES: usize = 8;

// 统一的参数错误构造：保持文案一致。
fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(message.into())
}

// 把 files 参数规整成只含 path/description 的对象数组；
// description 缺省时不留空字符串，事件 schema 会拒绝多余键。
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

/// 把文件作为交付物交给用户的工具。
///
/// # Errors
/// files 缺省、不是数组、超过上限、条目形状不对或 path 为空时返回
/// `ToolError::InvalidArgs`；工具本身不产生 IO 错误。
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

// 测试覆盖交付副作用、8 个文件的上限、空路径校验与 schema 断言。
#[cfg(test)]
mod tests {
    use super::*;
    use drust_tools::{Registry, ToolEffect};

    // 通过完整注册表调用，顺带验证工具名与注册路径。
    fn registry() -> Registry {
        let mut registry = Registry::new();
        crate::register_builtin(&mut registry).unwrap();
        registry
    }

    // 正常交付：回执计数正确，副作用里带完整清单。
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
        // 省略的 description 必须保持不存在：事件 schema 用 deny_unknown_fields，
        // 只把 description 当作可选字段。
        assert!(out.effects[0].data["files"][1].get("description").is_none());
    }

    // 上限本身可接受：8 个文件正好通过。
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

    // 超过上限 1 个即拒绝。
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

    // 空串与纯空白路径都算无效，不能交付“看不见的文件”。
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

    // schema 的 maxItems 与 required 必须与常量一致。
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
