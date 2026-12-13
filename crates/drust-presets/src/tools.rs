//! The tool plugins and their factories.

use std::sync::Arc;

use drust_kernel::{Ctx, KernelError, Plugin, Registry as FactoryRegistry, Result as KernelResult};
use drust_tools::{Result as ToolResult, Tool, ToolContext, ToolOutcome};
use drust_tools_builtin::{
    AskUserQuestion, EditFile, Jobs, ListDir, Memory, PersistentShell, Present, ReadFile, Shell,
    Skill, TodoWrite, WebFetch, WorkingDirectory, WriteFile,
};
use serde_json::{json, Value};

use crate::host::ToolHost;

/// Plugin id of the file tool group.
const FS_PLUGIN_ID: &str = "tool-fs";
/// Plugin id of the shell tool group.
const SHELL_PLUGIN_ID: &str = "tool-shell";
/// Plugin id of the agent bookkeeping tool group.
const AGENT_PLUGIN_ID: &str = "tool-agent";
/// Plugin id of the web tool group.
const WEB_PLUGIN_ID: &str = "tool-web";
/// Plugin id the `noop` factory builds.
const NOOP_PLUGIN_ID: &str = "tool-noop";

/// The file tool group (`tool-fs`): `read_file`, `write_file`, `list_dir`.
///
/// Configuration (the `[plugins.config]` table of the bundle row):
///
/// - `enabled` (boolean, default `true`): set to `false` to register no tools
///   at all; this is how a preset disables a whole tool group while keeping its
///   ordering row intact.
/// - `max_read_bytes` (non-negative integer, optional): lower the `read_file`
///   size limit before the built-in tool's own hard limit applies.
pub struct FsTools {
    enabled: bool,
    max_read_bytes: Option<u64>,
}

impl FsTools {
    /// The default file tool group.
    pub fn new() -> Self {
        Self {
            enabled: true,
            max_read_bytes: None,
        }
    }

    /// Cap `read_file` at `limit` bytes.
    pub fn with_max_read_bytes(mut self, limit: u64) -> Self {
        self.max_read_bytes = Some(limit);
        self
    }
}

impl Default for FsTools {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for FsTools {
    fn id(&self) -> &'static str {
        FS_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "enabled": {
                    "type": "boolean",
                    "description": "Register the file tools. False disables the whole group."
                },
                "max_read_bytes": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Lower the read_file size limit in bytes."
                }
            },
            "additionalProperties": false
        }))
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> KernelResult<()> {
        if !self.enabled {
            return Ok(());
        }
        let host = ctx.require::<ToolHost>()?;
        let read: Arc<dyn Tool> = match self.max_read_bytes {
            Some(limit) => Arc::new(LimitedRead {
                inner: ReadFile,
                max_bytes: limit,
            }),
            None => Arc::new(ReadFile),
        };
        let tools = vec![
            read,
            Arc::new(WriteFile) as Arc<dyn Tool>,
            Arc::new(ListDir) as Arc<dyn Tool>,
        ];
        register(&host, FS_PLUGIN_ID, tools)
    }
}

/// The shell tool group (`tool-shell`): the `shell` tool.
///
/// Configuration (the `[plugins.config]` table of the bundle row):
///
/// - `enabled` (boolean, default `true`): set to `false` to register no tools.
/// - `require_approval` (boolean, default `true`): whether the shell declares
///   that a human must approve each call. It is only a declaration: a host with
///   an `Allow` approval policy still runs the tool without prompting.
pub struct ShellTools {
    enabled: bool,
    require_approval: bool,
}

impl ShellTools {
    /// The default shell tool group: enabled, approval required.
    pub fn new() -> Self {
        Self {
            enabled: true,
            require_approval: true,
        }
    }
}

impl Default for ShellTools {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for ShellTools {
    fn id(&self) -> &'static str {
        SHELL_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "enabled": {
                    "type": "boolean",
                    "description": "Register the shell tool. False disables the whole group."
                },
                "require_approval": {
                    "type": "boolean",
                    "description": "Declare that a human must approve each shell call."
                }
            },
            "additionalProperties": false
        }))
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> KernelResult<()> {
        if !self.enabled {
            return Ok(());
        }
        let host = ctx.require::<ToolHost>()?;
        let tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(Gated::new(Shell, self.require_approval)),
            // A persistent interpreter keeps shell state (`$x`, `cd`) across calls;
            // it declares the same approval requirement because it can run anything.
            Arc::new(Gated::new(PersistentShell, self.require_approval)),
        ];
        register(&host, SHELL_PLUGIN_ID, tools)
    }
}

/// The agent bookkeeping tool group (`tool-agent`): `todo_write`, `present`,
/// `working_directory`, `skill`, `memory`, `edit_file`.
///
/// These tools never touch the session log themselves: they return
/// `ToolEffect` values, and the agent loop turns those into
/// `todo.written` / `deliverable.presented` events after the tool result is
/// durable.
///
/// Configuration (the `[plugins.config]` table of the bundle row):
///
/// - `enabled` (boolean, default `true`): set to `false` to register no tools.
pub struct AgentTools {
    enabled: bool,
}

impl AgentTools {
    /// The default agent tool group.
    pub fn new() -> Self {
        Self { enabled: true }
    }
}

impl Default for AgentTools {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for AgentTools {
    fn id(&self) -> &'static str {
        AGENT_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "enabled": {
                    "type": "boolean",
                    "description": "Register the agent bookkeeping tools. False disables the whole group."
                }
            },
            "additionalProperties": false
        }))
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> KernelResult<()> {
        if !self.enabled {
            return Ok(());
        }
        let host = ctx.require::<ToolHost>()?;
        let tools = vec![
            Arc::new(AskUserQuestion) as Arc<dyn Tool>,
            Arc::new(EditFile) as Arc<dyn Tool>,
            Arc::new(TodoWrite) as Arc<dyn Tool>,
            Arc::new(Present) as Arc<dyn Tool>,
            Arc::new(WorkingDirectory) as Arc<dyn Tool>,
            Arc::new(Skill) as Arc<dyn Tool>,
            Arc::new(Memory) as Arc<dyn Tool>,
            Arc::new(Jobs) as Arc<dyn Tool>,
        ];
        register(&host, AGENT_PLUGIN_ID, tools)
    }
}

/// The web tool group (`tool-web`): the `web_fetch` tool.
///
/// Fetching reaches other machines, so the group is a separate, non-critical
/// row: a preset can drop it without touching the file or shell tools.
///
/// Configuration (the `[plugins.config]` table of the bundle row):
///
/// - `enabled` (boolean, default `true`): set to `false` to register no tools.
pub struct WebTools {
    enabled: bool,
}

impl WebTools {
    /// The default web tool group.
    pub fn new() -> Self {
        Self { enabled: true }
    }
}

impl Default for WebTools {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for WebTools {
    fn id(&self) -> &'static str {
        WEB_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "enabled": {
                    "type": "boolean",
                    "description": "Register the web fetch tool. False disables the whole group."
                }
            },
            "additionalProperties": false
        }))
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> KernelResult<()> {
        if !self.enabled {
            return Ok(());
        }
        let host = ctx.require::<ToolHost>()?;
        register(
            &host,
            WEB_PLUGIN_ID,
            vec![Arc::new(WebFetch) as Arc<dyn Tool>],
        )
    }
}

/// A plugin that registers nothing.
///
/// Tests use it to exercise ordering, patching, and id validation without
/// pulling in real tools.
pub struct NoopPlugin {
    id: &'static str,
}

impl NoopPlugin {
    /// A no-op plugin carrying `id`.
    pub fn new(id: &'static str) -> Self {
        Self { id }
    }
}

impl Plugin for NoopPlugin {
    fn id(&self) -> &'static str {
        self.id
    }

    fn apply(&self, _ctx: &Ctx, _config: &Value) -> KernelResult<()> {
        Ok(())
    }
}

/// The plugin factories this crate ships, keyed by the name a bundle row uses.
pub(crate) fn factory_registry() -> FactoryRegistry {
    let mut registry = FactoryRegistry::new();
    registry.register("fs", Arc::new(fs_factory));
    registry.register("shell", Arc::new(shell_factory));
    registry.register("agent", Arc::new(agent_factory));
    registry.register("web_fetch", Arc::new(web_fetch_factory));
    registry.register("noop", Arc::new(noop_factory));
    registry
}

fn fs_factory(config: &Value) -> KernelResult<Box<dyn Plugin>> {
    let config = fs_config(config)?;
    Ok(Box::new(FsTools {
        enabled: config.enabled,
        max_read_bytes: config.max_read_bytes,
    }))
}

fn shell_factory(config: &Value) -> KernelResult<Box<dyn Plugin>> {
    let config = shell_config(config)?;
    Ok(Box::new(ShellTools {
        enabled: config.enabled,
        require_approval: config.require_approval,
    }))
}

fn agent_factory(config: &Value) -> KernelResult<Box<dyn Plugin>> {
    Ok(Box::new(AgentTools {
        enabled: agent_config(config)?,
    }))
}

fn web_fetch_factory(config: &Value) -> KernelResult<Box<dyn Plugin>> {
    Ok(Box::new(WebTools {
        enabled: web_config(config)?,
    }))
}

fn noop_factory(_config: &Value) -> KernelResult<Box<dyn Plugin>> {
    Ok(Box::new(NoopPlugin::new(NOOP_PLUGIN_ID)))
}

fn register(host: &ToolHost, plugin: &'static str, tools: Vec<Arc<dyn Tool>>) -> KernelResult<()> {
    let mut registry = host.registry();
    registry
        .register_all(tools)
        .map_err(|source| KernelError::Apply {
            id: plugin.to_string(),
            source: Box::new(source),
        })
}

/// A `read_file` wrapper that applies a configured byte cap before delegating.
struct LimitedRead {
    inner: ReadFile,
    max_bytes: u64,
}

#[async_trait::async_trait]
impl Tool for LimitedRead {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn schema(&self) -> Value {
        self.inner.schema()
    }

    fn parallel_safe(&self) -> bool {
        self.inner.parallel_safe()
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> ToolResult<ToolOutcome> {
        if let Some(raw) = args.get("path").and_then(Value::as_str) {
            let path = ctx.resolve(raw);
            match tokio::fs::metadata(&path).await {
                Ok(metadata) if metadata.is_file() && metadata.len() > self.max_bytes => {
                    return Ok(ToolOutcome::error(format!(
                        "file is {} bytes, larger than the configured {}-byte read limit",
                        metadata.len(),
                        self.max_bytes
                    )));
                }
                _ => {}
            }
        }
        self.inner.call(args, ctx).await
    }
}

/// A tool wrapper that fixes the approval policy of the tool it wraps.
struct Gated<T> {
    inner: T,
    approval: bool,
}

impl<T> Gated<T> {
    fn new(inner: T, approval: bool) -> Self {
        Self { inner, approval }
    }
}

#[async_trait::async_trait]
impl<T: Tool + 'static> Tool for Gated<T> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn schema(&self) -> Value {
        self.inner.schema()
    }

    fn parallel_safe(&self) -> bool {
        self.inner.parallel_safe()
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        self.approval
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> ToolResult<ToolOutcome> {
        self.inner.call(args, ctx).await
    }
}

#[derive(Debug, Clone)]
struct FsConfig {
    enabled: bool,
    max_read_bytes: Option<u64>,
}

impl Default for FsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_read_bytes: None,
        }
    }
}

#[derive(Debug, Clone)]
struct ShellConfig {
    enabled: bool,
    require_approval: bool,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            require_approval: true,
        }
    }
}

fn fs_config(config: &Value) -> KernelResult<FsConfig> {
    let mut parsed = FsConfig::default();
    let Some(fields) = config_fields(config, FS_PLUGIN_ID)? else {
        return Ok(parsed);
    };
    for (key, value) in fields {
        match key.as_str() {
            "enabled" => parsed.enabled = boolean_field(FS_PLUGIN_ID, key, value)?,
            "max_read_bytes" => {
                parsed.max_read_bytes = Some(unsigned_field(FS_PLUGIN_ID, key, value)?);
            }
            other => {
                return Err(config_error(
                    FS_PLUGIN_ID,
                    format!("unknown configuration field {other:?}"),
                ))
            }
        }
    }
    Ok(parsed)
}

fn agent_config(config: &Value) -> KernelResult<bool> {
    enabled_config(config, AGENT_PLUGIN_ID)
}

fn web_config(config: &Value) -> KernelResult<bool> {
    enabled_config(config, WEB_PLUGIN_ID)
}

fn enabled_config(config: &Value, plugin: &'static str) -> KernelResult<bool> {
    let mut enabled = true;
    let Some(fields) = config_fields(config, plugin)? else {
        return Ok(enabled);
    };
    for (key, value) in fields {
        match key.as_str() {
            "enabled" => enabled = boolean_field(plugin, key, value)?,
            other => {
                return Err(config_error(
                    plugin,
                    format!("unknown configuration field {other:?}"),
                ))
            }
        }
    }
    Ok(enabled)
}

fn shell_config(config: &Value) -> KernelResult<ShellConfig> {
    let mut parsed = ShellConfig::default();
    let Some(fields) = config_fields(config, SHELL_PLUGIN_ID)? else {
        return Ok(parsed);
    };
    for (key, value) in fields {
        match key.as_str() {
            "enabled" => parsed.enabled = boolean_field(SHELL_PLUGIN_ID, key, value)?,
            "require_approval" => {
                parsed.require_approval = boolean_field(SHELL_PLUGIN_ID, key, value)?;
            }
            other => {
                return Err(config_error(
                    SHELL_PLUGIN_ID,
                    format!("unknown configuration field {other:?}"),
                ))
            }
        }
    }
    Ok(parsed)
}

/// The explicit configuration table, when the layer named one.
///
/// A missing `[plugins.config]` table deserializes to JSON null; treat it as an
/// empty object so the plugin defaults apply.
fn config_fields<'a>(
    config: &'a Value,
    plugin: &'static str,
) -> KernelResult<Option<&'a serde_json::Map<String, Value>>> {
    if config.is_null() {
        return Ok(None);
    }
    match config.as_object() {
        Some(fields) => Ok(Some(fields)),
        None => Err(config_error(
            plugin,
            format!("configuration must be a table, got {}", value_kind(config)),
        )),
    }
}

fn boolean_field(plugin: &'static str, key: &str, value: &Value) -> KernelResult<bool> {
    value.as_bool().ok_or_else(|| {
        config_error(
            plugin,
            format!("{key} must be a boolean, got {}", value_kind(value)),
        )
    })
}

fn unsigned_field(plugin: &'static str, key: &str, value: &Value) -> KernelResult<u64> {
    value.as_u64().ok_or_else(|| {
        config_error(
            plugin,
            format!(
                "{key} must be a non-negative integer, got {}",
                value_kind(value)
            ),
        )
    })
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "a table",
    }
}

fn config_error(plugin: &'static str, message: String) -> KernelError {
    KernelError::Apply {
        id: plugin.to_string(),
        source: Box::new(ConfigError { message }),
    }
}

#[derive(Debug)]
struct ConfigError {
    message: String,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid configuration: {}", self.message)
    }
}

impl std::error::Error for ConfigError {}
