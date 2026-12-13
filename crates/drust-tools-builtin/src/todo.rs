//! `todo_write`：整体替换会话的待办清单。
//!
//! 工具只负责参数校验与给模型看的清单文本；真正记账是 loop 的事：
//! 调用携带一条 `todo.written` 副作用，由 runner 转写成事件。
//! 关键不变量：每次调用都是全量替换（空数组即清空），上限 MAX_TODOS 条。

use serde_json::{json, Value};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// 单次调用能写入的最长清单条数；与 schema 的 `maxItems` 保持一致。
const MAX_TODOS: usize = 100;

/// schema 接受的状态集合；同时用于校验与枚举声明。
const STATUSES: [&str; 3] = ["pending", "in_progress", "completed"];

// 统一的参数错误构造：保持错误文案一致，也省去到处写 ToolError::InvalidArgs。
fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(message.into())
}

// 解析并校验 todos 参数，产出规整过的 JSON 数组；错误信息带下标便于模型定位。
fn parse_todos(args: &Value) -> Result<Vec<Value>> {
    let items = args
        .get("todos")
        .ok_or_else(|| invalid("todos is required"))?
        .as_array()
        .ok_or_else(|| invalid("todos must be an array"))?;
    if items.len() > MAX_TODOS {
        return Err(invalid(format!(
            "todos has {} items; at most {MAX_TODOS} are allowed",
            items.len()
        )));
    }

    let mut todos = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let item = item
            .as_object()
            .ok_or_else(|| invalid(format!("todos[{index}] must be an object")))?;
        let content = item
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid(format!("todos[{index}].content must be a string")))?;
        let status = item
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid(format!("todos[{index}].status must be a string")))?;
        if !STATUSES.contains(&status) {
            return Err(invalid(format!(
                "todos[{index}].status must be one of pending, in_progress, completed"
            )));
        }
        todos.push(json!({"content": content, "status": status}));
    }
    Ok(todos)
}

// 状态到清单标记的映射，分隔符固定为半角，保证文本可被稳定断言。
fn marker(status: &str) -> &'static str {
    match status {
        "completed" => "[x]",
        "in_progress" => "[~]",
        _ => "[ ]",
    }
}

fn checklist(todos: &[Value]) -> String {
    if todos.is_empty() {
        return "(todo list is empty)".to_string();
    }
    todos
        .iter()
        .map(|todo| {
            let content = todo
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let status = todo
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            format!("- {} {content}", marker(status))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 整体替换会话待办清单的工具。
pub struct TodoWrite;

#[async_trait::async_trait]
impl Tool for TodoWrite {
    fn name(&self) -> &str {
        "todo_write"
    }

    fn description(&self) -> &str {
        "Replace the session's todo list with the given items. Each call replaces the \
         previous list, and an empty list clears it. Report progress by updating \
         statuses: pending, in_progress, completed."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {
                    "type": "array",
                    "maxItems": MAX_TODOS,
                    "description": "The complete list, replacing the previous one.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "content": {
                                "type": "string",
                                "description": "What needs to be done."
                            },
                            "status": {
                                "type": "string",
                                "enum": STATUSES,
                                "description": "Current state of the item."
                            }
                        },
                        "required": ["content", "status"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["todos"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
        let todos = parse_todos(&args)?;
        let text = checklist(&todos);
        Ok(ToolOutcome::ok(text).with_effect("todo.written", json!({"todos": todos})))
    }
}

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

    // schema 的状态枚举、上限与封闭对象必须与常量一致。
    #[test]
    fn schema_enforces_the_status_enum() {
        let schema = TodoWrite.schema();
        let status = &schema["properties"]["todos"]["items"]["properties"]["status"];
        assert_eq!(status["type"], "string");
        assert_eq!(
            status["enum"],
            json!(["pending", "in_progress", "completed"])
        );
        assert_eq!(schema["properties"]["todos"]["maxItems"], json!(MAX_TODOS));
        assert_eq!(schema["required"], json!(["todos"]));
        assert_eq!(schema["additionalProperties"], json!(false));
    }

    // 成功路径：清单文本带标记，副作用里是规整后的 todos。
    #[tokio::test]
    async fn writes_a_checklist_and_a_todo_effect() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "todo_write",
                json!({"todos": [
                    {"content": "read spec", "status": "completed"},
                    {"content": "write code", "status": "in_progress"},
                    {"content": "run tests", "status": "pending"}
                ]}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();

        assert!(!out.is_error, "{}", out.content);
        assert_eq!(
            out.content,
            "- [x] read spec\n- [~] write code\n- [ ] run tests"
        );
        assert_eq!(
            out.effects,
            vec![ToolEffect::new(
                "todo.written",
                json!({"todos": [
                    {"content": "read spec", "status": "completed"},
                    {"content": "write code", "status": "in_progress"},
                    {"content": "run tests", "status": "pending"}
                ]})
            )]
        );
    }

    // 空数组是合法输入，语义是清空清单。
    #[tokio::test]
    async fn empty_list_clears_the_todos() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "todo_write",
                json!({"todos": []}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.content, "(todo list is empty)");
        assert_eq!(
            out.effects,
            vec![ToolEffect::new("todo.written", json!({"todos": []}))]
        );
    }

    // 上限本身可接受：100 条正好通过。
    #[tokio::test]
    async fn accepts_one_hundred_items() {
        let dir = tempfile::tempdir().unwrap();
        let todos: Vec<Value> = (0..MAX_TODOS)
            .map(|index| json!({"content": format!("item {index}"), "status": "pending"}))
            .collect();
        let out = registry()
            .call(
                "todo_write",
                json!({"todos": todos}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let written = out.effects[0].data["todos"].as_array().unwrap();
        assert_eq!(written.len(), MAX_TODOS);
    }

    // 超过上限 1 条即拒绝，避免一次写入撑爆上下文。
    #[tokio::test]
    async fn rejects_more_than_one_hundred_items() {
        let dir = tempfile::tempdir().unwrap();
        let todos: Vec<Value> = (0..=MAX_TODOS)
            .map(|index| json!({"content": format!("item {index}"), "status": "pending"}))
            .collect();
        let out = registry()
            .call(
                "todo_write",
                json!({"todos": todos}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
    }

    // 未知状态必须是参数错误，而不是静默归一化。
    #[tokio::test]
    async fn rejects_an_unknown_status() {
        let dir = tempfile::tempdir().unwrap();
        let out = registry()
            .call(
                "todo_write",
                json!({"todos": [{"content": "x", "status": "done"}]}),
                &ToolContext::new(dir.path()),
            )
            .await;
        assert!(matches!(out, Err(ToolError::InvalidArgs(_))));
    }
}
