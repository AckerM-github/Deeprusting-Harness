//! 内置工具插件与它们的工厂：把 `drust-tools-builtin` 的工具按组接进 kernel。
//!
//! 每个插件组对应一个预设行（`tool-fs` / `tool-shell` / `tool-agent` / `tool-web`），
//! 通过 kernel 的 `ToolHost` 服务把工具注册进同一张表。
//! 本文件不实现工具本身，也不装配运行时行；只负责“配置解析 → 工具实例 → 注册”。
//! 关键不变量：配置字段未知即报错；`enabled = false` 注册零个工具但保留行与排序。

use std::sync::Arc;

use drust_kernel::{
    Ctx, KernelError, Plugin, Registry as FactoryRegistry, Result as KernelResult, ServiceKey,
};
use drust_ptc::RunCodeTool;
use drust_tools::{Result as ToolResult, Tool, ToolContext, ToolOutcome};
use drust_tools_builtin::{
    AskUserQuestion, EditFile, ExitPlanMode, Goal, Jobs, ListDir, Memory, PersistentShell, Present,
    ReadFile, Shell, Skill, TodoWrite, WebFetch, WorkingDirectory, WriteFile,
};
use serde_json::{json, Value};

use crate::host::{ToolHost, TOOL_HOST_SERVICE};

/// 文件工具组的插件 id。
const FS_PLUGIN_ID: &str = "tool-fs";
/// shell 工具组的插件 id。
const SHELL_PLUGIN_ID: &str = "tool-shell";
/// agent 记账工具组（todo/present/skill/memory…）的插件 id。
const AGENT_PLUGIN_ID: &str = "tool-agent";
/// web 工具组的插件 id。
const WEB_PLUGIN_ID: &str = "tool-web";
/// PTC `run_code` 工具行的插件 id。
const RUN_CODE_PLUGIN_ID: &str = "tool-run-code";
/// `noop` 工厂构造出的插件 id。
const NOOP_PLUGIN_ID: &str = "tool-noop";

/// 文件工具组（`tool-fs`）：`read_file`、`write_file`、`list_dir`。
///
/// 配置（bundle 行的 `[plugins.config]` 表）：
///
/// - `enabled`（布尔，默认 `true`）：设为 `false` 时不注册任何工具；
///   预设借此停用整组工具，同时保留其排序行。
/// - `max_read_bytes`（非负整数，可选）：在工具自身硬上限之前再收一道
///   `read_file` 的字节上限。
pub struct FsTools {
    enabled: bool,
    max_read_bytes: Option<u64>,
}

impl FsTools {
    /// 默认文件工具组：启用，不额外限制读取字节数。
    pub fn new() -> Self {
        Self {
            enabled: true,
            max_read_bytes: None,
        }
    }

    /// 把 `read_file` 的读取上限压到 `limit` 字节。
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

    fn requires(&self) -> &'static [ServiceKey] {
        &[TOOL_HOST_SERVICE]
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

/// shell 工具组（`tool-shell`）：`shell` 与持久解释器。
///
/// 配置（bundle 行的 `[plugins.config]` 表）：
///
/// - `enabled`（布尔，默认 `true`）：设为 `false` 时不注册任何工具。
/// - `require_approval`（布尔，默认 `true`）：声明每次调用都需要人工审批。
///   这只是“声明”：审批策略为 `Allow` 的宿主仍会直接执行、不弹提示。
pub struct ShellTools {
    enabled: bool,
    require_approval: bool,
}

impl ShellTools {
    /// 默认 shell 工具组：启用，且声明需要审批。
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

    fn requires(&self) -> &'static [ServiceKey] {
        &[TOOL_HOST_SERVICE]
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
            // 持久解释器跨调用保留 shell 状态（`$x`、`cd`），因此和普通 shell
            // 一样声明审批要求：它同样能执行任意命令。
            Arc::new(Gated::new(PersistentShell, self.require_approval)),
        ];
        register(&host, SHELL_PLUGIN_ID, tools)
    }
}

/// agent 记账工具组（`tool-agent`）：`todo_write`、`present`、
/// `working_directory`、`skill`、`memory`、`edit_file` 等。
///
/// 这些工具自身不碰会话日志：只返回 `ToolEffect`，由 agent loop 在工具结果
/// 落盘之后转写成 `todo.written` / `deliverable.presented` 事件。
///
/// 配置（bundle 行的 `[plugins.config]` 表）：
///
/// - `enabled`（布尔，默认 `true`）：设为 `false` 时不注册任何工具。
pub struct AgentTools {
    enabled: bool,
}

impl AgentTools {
    /// 默认 agent 记账工具组。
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

    fn requires(&self) -> &'static [ServiceKey] {
        &[TOOL_HOST_SERVICE]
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
            Arc::new(ExitPlanMode) as Arc<dyn Tool>,
            Arc::new(Goal) as Arc<dyn Tool>,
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

/// web 工具组（`tool-web`）：`web_fetch` 工具。
///
/// 抓取会访问外部机器，所以单独成一行且非 critical：预设可以整组去掉它，
/// 不影响文件与 shell 工具。
///
/// 配置（bundle 行的 `[plugins.config]` 表）：
///
/// - `enabled`（布尔，默认 `true`）：设为 `false` 时不注册任何工具。
pub struct WebTools {
    enabled: bool,
}

impl WebTools {
    /// 默认 web 工具组。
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

    fn requires(&self) -> &'static [ServiceKey] {
        &[TOOL_HOST_SERVICE]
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

/// PTC 工具行（`tool-run-code`）：只在启用时把 [`RunCodeTool`] 注册进共享工具表。
///
/// 默认配置 `enabled = false`：默认工具表里没有 `run_code`，工具数与名称不变；
/// 真正执行由 `runtime-ptc` 行装配的 `PtcExecutor` 完成，PTC 模式下模型可见表也由
/// `PtcService` 用同一份 [`RunCodeTool`] 定义提供。本行主要用于让插件页/schema 能
/// 发现 `run_code` 工具声明，以及允许显式启用该工具条目。
///
/// 配置（bundle 行的 `[plugins.config]` 表）：
///
/// - `enabled`（布尔，默认 `false`）：设为 `true` 时注册 `run_code` 工具条目。
pub struct RunCodeTools {
    enabled: bool,
}

impl RunCodeTools {
    /// 默认关闭：不注册 `run_code` 工具。
    pub fn new() -> Self {
        Self { enabled: false }
    }
}

impl Default for RunCodeTools {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for RunCodeTools {
    fn id(&self) -> &'static str {
        RUN_CODE_PLUGIN_ID
    }

    fn requires(&self) -> &'static [ServiceKey] {
        &[TOOL_HOST_SERVICE]
    }

    fn schema(&self) -> Option<Value> {
        Some(json!({
            "type": "object",
            "properties": {
                "enabled": {
                    "type": "boolean",
                    "description": "Register the run_code tool entry. Off by default so the tool list is unchanged."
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
            RUN_CODE_PLUGIN_ID,
            vec![Arc::new(RunCodeTool::new()) as Arc<dyn Tool>],
        )
    }
}

/// 什么都不注册的插件。
///
/// 测试用它验证排序、打补丁与 id 校验，避免拉进真实工具。
pub struct NoopPlugin {
    id: &'static str,
}

impl NoopPlugin {
    /// 构造一个携带 `id` 的空插件。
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

/// 本 crate 提供的插件工厂，按 bundle 行里使用的名字索引。
pub(crate) fn factory_registry() -> FactoryRegistry {
    let mut registry = FactoryRegistry::new();
    registry.register("fs", Arc::new(fs_factory));
    registry.register("shell", Arc::new(shell_factory));
    registry.register("agent", Arc::new(agent_factory));
    registry.register("web_fetch", Arc::new(web_fetch_factory));
    registry.register("run_code", Arc::new(run_code_factory));
    registry.register("noop", Arc::new(noop_factory));
    registry
}

/// 本 crate 提供的内置工具行工厂名，已排序。
pub fn tool_factory_names() -> Vec<&'static str> {
    vec!["agent", "fs", "noop", "run_code", "shell", "web_fetch"]
}

/// 按工厂名构建一个工具行插件；未知工厂返回 `Ok(None)`，配置错误返回
/// kernel 错误（`Apply` / `Config`）。
///
/// 这是 runtime 把工具行挂到主 kernel 的唯一入口：drust-presets 不再自己组
/// kernel，也不再把工具表塞进第二层 sub-kernel。
///
/// # Errors
///
/// 行配置无法解析时返回带插件 id 的 [drust_kernel::KernelError]。
pub fn build_tool_plugin(
    plugin: &str,
    config: &Value,
) -> Result<Option<Box<dyn Plugin>>, KernelError> {
    let built = match plugin {
        "fs" => fs_factory(config),
        "shell" => shell_factory(config),
        "agent" => agent_factory(config),
        "web_fetch" => web_fetch_factory(config),
        "run_code" => run_code_factory(config),
        "noop" => noop_factory(config),
        _ => return Ok(None),
    }?;
    Ok(Some(built))
}

fn fs_factory(config: &Value) -> KernelResult<Box<dyn Plugin>> {
    let config = fs_config(config)?;
    Ok(Box::new(FsTools {
        enabled: config.enabled,
        max_read_bytes: config.max_read_bytes,
    }))
}

// 各工厂都先做严格配置解析再构造插件：未知字段直接失败，避免配置写错却静默生效。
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

fn run_code_factory(config: &Value) -> KernelResult<Box<dyn Plugin>> {
    Ok(Box::new(RunCodeTools {
        enabled: run_code_config(config)?,
    }))
}

fn noop_factory(_config: &Value) -> KernelResult<Box<dyn Plugin>> {
    Ok(Box::new(NoopPlugin::new(NOOP_PLUGIN_ID)))
}

fn register(host: &ToolHost, plugin: &'static str, tools: Vec<Arc<dyn Tool>>) -> KernelResult<()> {
    let mut registry = host.registry();
    registry
        .register_all(tools)
        // 把工具层错误包成 KernelError::Apply 并带上插件 id，
        // 这样报错能指出是哪一行 / 哪个工厂出的问题。
        .map_err(|source| KernelError::Apply {
            id: plugin.to_string(),
            source: Box::new(source),
        })
}

/// `read_file` 的包装器：委托之前先按配置的字节上限挡一次。
///
/// 只对已存在的普通文件检查大小；不存在则交给内层工具去报标准错误。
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

/// 固定审批策略的工具包装器：内层工具的其余行为与元数据全部转发。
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

fn run_code_config(config: &Value) -> KernelResult<bool> {
    enabled_config_default(config, RUN_CODE_PLUGIN_ID, false)
}

fn enabled_config(config: &Value, plugin: &'static str) -> KernelResult<bool> {
    enabled_config_default(config, plugin, true)
}

fn enabled_config_default(
    config: &Value,
    plugin: &'static str,
    default: bool,
) -> KernelResult<bool> {
    let mut enabled = default;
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

/// 取显式配置表；层里没写配置时为 `None`。
///
/// 缺 `[plugins.config]` 会反序列化成 JSON null，这里统一当作“没给配置”，
/// 走插件默认值。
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

// 把 JSON 值映射成人话里的类型名，仅用于错误信息。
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
