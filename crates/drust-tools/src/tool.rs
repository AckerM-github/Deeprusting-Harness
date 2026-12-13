//! The tool seam.
//!
//! A tool is a name, a JSON Schema for its arguments, and an async call. It
//! knows nothing about the model or the session log: it returns content and the
//! loop turns that into a `tool.result` event.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::Value;

use crate::error::Result;

/// A session-level fact a tool asked the loop to record, beyond its text.
///
/// The tool layer never touches the log: it names an event kind and hands over
/// a payload, and the loop decides whether that kind is one it may write.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolEffect {
    /// Event type the tool wants written, e.g. `todo.written`.
    pub kind: String,
    /// Event payload, already shaped like the session schema expects.
    pub data: Value,
}

impl ToolEffect {
    /// An effect of `kind` carrying `data`.
    pub fn new(kind: impl Into<String>, data: Value) -> Self {
        Self {
            kind: kind.into(),
            data,
        }
    }
}

/// What a tool produced.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutcome {
    /// Text the model will see.
    pub content: String,
    /// True when the content describes a failure rather than a result.
    pub is_error: bool,
    /// Facts the loop should append after the tool result.
    pub effects: Vec<ToolEffect>,
}

impl ToolOutcome {
    /// A successful result.
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            effects: Vec::new(),
        }
    }

    /// A failure the model should see and can react to.
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            effects: Vec::new(),
        }
    }

    /// Attach a session effect the loop should record.
    pub fn with_effect(mut self, kind: impl Into<String>, data: Value) -> Self {
        self.effects.push(ToolEffect::new(kind, data));
        self
    }
}

/// Everything a tool may touch while it runs.
#[derive(Clone)]
pub struct ToolContext {
    cwd: PathBuf,
    cancelled: Arc<AtomicBool>,
    sandbox: Option<Arc<dyn drust_sandbox::Sandbox>>,
}

impl ToolContext {
    /// A context rooted at `cwd`.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            cancelled: Arc::new(AtomicBool::new(false)),
            sandbox: None,
        }
    }

    /// Share a cancellation flag with the loop.
    pub fn with_cancel_flag(cwd: impl Into<PathBuf>, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            cwd: cwd.into(),
            cancelled,
            sandbox: None,
        }
    }

    /// Run this tool under an OS-level sandbox.
    pub fn with_sandbox(mut self, sandbox: Arc<dyn drust_sandbox::Sandbox>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// The sandbox the loop attached, if any.
    pub fn sandbox(&self) -> Option<Arc<dyn drust_sandbox::Sandbox>> {
        self.sandbox.clone()
    }

    /// Directory relative paths resolve against.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Resolve a model-supplied path against the cwd.
    pub fn resolve(&self, path: &str) -> PathBuf {
        let path = Path::new(path);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }

    /// Ask the loop whether the turn was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// The shared cancellation flag.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }
}

/// One capability the model can call.
#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    /// Name the model must use.
    fn name(&self) -> &str;

    /// One-paragraph description for the model.
    fn description(&self) -> &str;

    /// JSON Schema for the argument object.
    fn schema(&self) -> Value;

    /// Whether calls to this tool may run alongside other calls.
    fn parallel_safe(&self) -> bool {
        true
    }

    /// Whether the loop must ask a human before running this call.
    fn requires_approval(&self, _args: &Value) -> bool {
        false
    }

    /// Whether this call is a question to the user rather than an action.
    ///
    /// The loop resolves these itself: it writes `question.requested`, waits for
    /// an answer, and writes `question.answered` before recording the tool
    /// result. A tool that returns true here is never executed, so it must not
    /// have side effects.
    fn asks_user(&self) -> bool {
        false
    }

    /// Run the call. The loop records whatever comes back as a tool result.
    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome>;
}

/// A tool spec as the model layer needs it, before it becomes provider JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpecView {
    /// Tool name.
    pub name: String,
    /// Description.
    pub description: String,
    /// JSON Schema for arguments.
    pub schema: Value,
}

/// Names that may never be registered, because they collide with the protocol.
pub fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
}
