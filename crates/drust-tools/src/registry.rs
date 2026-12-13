//! 一个会话可调用的工具集合。
//!
//! 用 `BTreeMap` 按名字索引：遍历顺序与注册顺序无关，保证工具清单、并发批次顺序确定。
//! 这里只管注册、查找与分发；审批、veto、日志仍由 turn 循环决定。

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;

use crate::error::{Result, ToolError};
use crate::tool::{valid_tool_name, Tool, ToolContext, ToolOutcome, ToolSpecView};

/// 名字到工具的映射表，遍历顺序按名字排序、可复现。
#[derive(Default, Clone)]
pub struct Registry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Registry {
    /// 新建空表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册一个工具。
    ///
    /// # Errors
    ///
    /// 名字不满足 `valid_tool_name` 返回 `InvalidArgs`；重名返回 `Duplicate`。
    pub fn register(&mut self, tool: Arc<dyn Tool>) -> Result<()> {
        let name = tool.name().to_string();
        if !valid_tool_name(&name) {
            return Err(ToolError::InvalidArgs(format!("bad tool name {name:?}")));
        }
        if self.tools.contains_key(&name) {
            return Err(ToolError::Duplicate(name));
        }
        self.tools.insert(name, tool);
        Ok(())
    }

    /// 批量注册；任一失败即整体返回错误（此前已注册的项不会回滚）。
    pub fn register_all(&mut self, tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> Result<()> {
        for tool in tools {
            self.register(tool)?;
        }
        Ok(())
    }

    /// 按名字取工具；共享 `Arc`，调用方无需持有所有权。
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// 已注册的名字，按字典序排列。
    pub fn names(&self) -> Vec<&str> {
        self.tools.keys().map(String::as_str).collect()
    }

    /// 表是否为空。
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// 工具数量。
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// 所有工具的规格，按名字排序；用于拼系统提示与 provider 请求。
    pub fn specs(&self) -> Vec<ToolSpecView> {
        self.tools
            .values()
            .map(|tool| ToolSpecView {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                schema: tool.schema(),
            })
            .collect()
    }

    /// 名为 `name` 的调用能否与其他调用重叠；未注册的工具视为不安全（返回 false）。
    pub fn parallel_safe(&self, name: &str) -> bool {
        self.tools
            .get(name)
            .map(|t| t.parallel_safe())
            .unwrap_or(false)
    }

    /// 本次带 `args` 的调用是否必须人工审批；未注册的工具返回 false（稍后会在 call 时报 Unknown）。
    pub fn requires_approval(&self, name: &str, args: &Value) -> bool {
        self.tools
            .get(name)
            .map(|tool| tool.requires_approval(args))
            .unwrap_or(false)
    }

    /// 该工具是否只是向用户提问（由 loop 代为处理，不真正执行）。
    pub fn asks_user(&self, name: &str) -> bool {
        self.tools
            .get(name)
            .map(|tool| tool.asks_user())
            .unwrap_or(false)
    }

    /// 分发一次调用。
    ///
    /// # Errors
    ///
    /// 工具未注册时返回 `ToolError::Unknown`；其余错误由工具自身返回。
    pub async fn call(&self, name: &str, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let tool = self
            .get(name)
            .ok_or_else(|| ToolError::Unknown(name.to_string()))?;
        tool.call(args, ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 测试替身：回显 text 参数，并发安全性可配置。
    struct Echo {
        name: &'static str,
        parallel: bool,
    }

    #[async_trait::async_trait]
    impl Tool for Echo {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "echo the text argument"
        }
        fn schema(&self) -> Value {
            json!({"type": "object", "properties": {"text": {"type": "string"}}})
        }
        fn parallel_safe(&self) -> bool {
            self.parallel
        }
        async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome> {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("text is required".into()))?;
            Ok(ToolOutcome::ok(text))
        }
    }

    // 注册、调用、规格导出与并发安全标记应保持一致。
    #[tokio::test]
    async fn registers_and_calls() {
        let mut registry = Registry::new();
        registry
            .register(Arc::new(Echo {
                name: "echo",
                parallel: true,
            }))
            .unwrap();

        let ctx = ToolContext::new(".");
        let out = registry
            .call("echo", json!({"text": "hi"}), &ctx)
            .await
            .unwrap();
        assert_eq!(out, ToolOutcome::ok("hi"));
        assert!(registry.parallel_safe("echo"));
        assert_eq!(registry.specs()[0].name, "echo");
    }

    // 重名与非法名字必须在注册阶段被拒，而不是拖到调用时。
    #[test]
    fn duplicates_and_bad_names_are_rejected() {
        let mut registry = Registry::new();
        registry
            .register(Arc::new(Echo {
                name: "echo",
                parallel: true,
            }))
            .unwrap();
        let duplicate = registry.register(Arc::new(Echo {
            name: "echo",
            parallel: true,
        }));
        assert!(matches!(duplicate, Err(ToolError::Duplicate(_))));
        let bad = registry.register(Arc::new(Echo {
            name: "9bad name",
            parallel: true,
        }));
        assert!(matches!(bad, Err(ToolError::InvalidArgs(_))));
    }

    // 未注册的名字调用返回 Unknown，而不是 panic 或静默成功。
    #[tokio::test]
    async fn unknown_tool_is_an_error() {
        let registry = Registry::new();
        let out = registry
            .call("nope", json!({}), &ToolContext::new("."))
            .await;
        assert!(matches!(out, Err(ToolError::Unknown(_))));
    }
}
