//! The set of tools one session can call.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;

use crate::error::{Result, ToolError};
use crate::tool::{valid_tool_name, Tool, ToolContext, ToolOutcome, ToolSpecView};

/// A name-to-tool table with no ordering surprises.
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
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a tool. Duplicate names are a programming error.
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

    /// Add several tools.
    pub fn register_all(&mut self, tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> Result<()> {
        for tool in tools {
            self.register(tool)?;
        }
        Ok(())
    }

    /// Look one up.
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    /// Registered names, sorted.
    pub fn names(&self) -> Vec<&str> {
        self.tools.keys().map(String::as_str).collect()
    }

    /// Whether anything is registered.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Number of tools.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Specs for every tool, sorted by name.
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

    /// Whether a call may overlap other calls.
    pub fn parallel_safe(&self, name: &str) -> bool {
        self.tools
            .get(name)
            .map(|t| t.parallel_safe())
            .unwrap_or(false)
    }

    /// Whether a human must approve this specific call.
    pub fn requires_approval(&self, name: &str, args: &Value) -> bool {
        self.tools
            .get(name)
            .map(|tool| tool.requires_approval(args))
            .unwrap_or(false)
    }

    /// Whether this tool only asks the user a question.
    pub fn asks_user(&self, name: &str) -> bool {
        self.tools
            .get(name)
            .map(|tool| tool.asks_user())
            .unwrap_or(false)
    }

    /// Run one call.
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

    #[tokio::test]
    async fn unknown_tool_is_an_error() {
        let registry = Registry::new();
        let out = registry
            .call("nope", json!({}), &ToolContext::new("."))
            .await;
        assert!(matches!(out, Err(ToolError::Unknown(_))));
    }
}
