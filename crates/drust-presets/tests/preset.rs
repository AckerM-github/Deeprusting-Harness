//! 预设加载器与内置工具行工厂的集成测试。
//!
//! 覆盖：内置预设的行清单、用户层的补丁语义、工具行工厂配置校验与错误归因、
//! 以及工具行构建出的工具能真正读写文件。预设加载只产出声明式行，不再自建
//! 第二层 kernel；工具行由 runtime 挂到主 kernel 上。
//! 这些测试只读仓库内 `presets/*.toml` 并在临时目录里造用户层，不联网、不写仓库。

use std::path::Path;
use std::sync::Arc;

use drust_kernel::{Ctx, KernelError, PluginKind, Services};
use drust_presets::{
    build_tool_plugin, builtin_names, factory_registry, layers, load, locate_failure_in_layers,
    locate_plugin_line, tool_factory_names, PresetError, PresetOptions, ToolHost,
};
use drust_tools::{Registry, ToolContext};
use serde_json::json;
use tempfile::TempDir;

fn write_file(dir: &Path, relative: &str, content: &str) {
    // 统一用正斜杠拼相对路径，Windows 下 PathBuf::join 也能正确解析。
    let path = dir.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create fixture directories");
    }
    std::fs::write(path, content).expect("write fixture file");
}

fn names(registry: &Registry) -> Vec<String> {
    registry.names().into_iter().map(str::to_owned).collect()
}

/// 按工具行构建一份工具表：直接对工具插件调用 apply，不经 kernel（预设不再自带 kernel）。
fn tool_registry_result(data_dir: Option<&Path>, name: &str) -> Result<Registry, String> {
    let preset = load(data_dir, name).map_err(|error| error.to_string())?;
    let services = Arc::new(Services::new());
    let host = ToolHost::new(Registry::new());
    services
        .provide(host.clone())
        .expect("standalone tool registry can seed ToolHost");
    for row in preset.tool_rows() {
        let plugin = build_tool_plugin(&row.plugin, &row.config)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("missing tool factory {} for row {}", row.plugin, row.id))?;
        let ctx = Ctx::new(Arc::clone(&services), plugin.id());
        plugin
            .apply(&ctx, &row.config)
            .map_err(|error| error.to_string())?;
    }
    let registry = host.registry().clone();
    Ok(registry)
}

fn tool_registry(data_dir: Option<&Path>, name: &str) -> Registry {
    tool_registry_result(data_dir, name).expect("tool rows assemble")
}

#[test]
// 标准预设的工具行注册全部内置工具（含 goal 与 exit_plan_mode），名称稳定。
fn standard_tool_rows_build_the_whole_builtin_tool_set() {
    let tools = tool_registry(None, "standard");
    assert_eq!(
        names(&tools),
        [
            "ask_user_question",
            "edit_file",
            "exit_plan_mode",
            "goal",
            "jobs",
            "list_dir",
            "memory",
            "present",
            "read_file",
            "shell",
            "shell_persistent",
            "skill",
            "todo_write",
            "web_fetch",
            "working_directory",
            "write_file",
        ]
    );
    let preset = load(None, "standard").expect("standard loads");
    assert_eq!(
        preset
            .tool_rows()
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        [
            "tool-fs",
            "tool-agent",
            "tool-shell",
            "tool-web",
            "tool-run-code"
        ]
    );
}

#[test]
// 每个工具都要有非空描述与对象型 schema，且两次加载结果完全一致。
fn standard_tool_specs_have_schemas_and_a_stable_order() {
    let tools = tool_registry(None, "standard");
    let specs = tools.specs();
    for spec in &specs {
        assert!(
            !spec.description.is_empty(),
            "{} has no description",
            spec.name
        );
        assert!(
            spec.schema.is_object(),
            "{} has no schema object",
            spec.name
        );
        assert!(
            spec.schema.get("properties").is_some(),
            "{} schema has no properties",
            spec.name
        );
    }
    // 加载两次必须产出完全相同的工具表（加载是纯只读的）。
    let again = tool_registry(None, "standard");
    assert_eq!(specs, again.specs());
}

#[test]
// 最小预设只有文件工具，不注册 shell。
fn minimal_has_file_tools_but_no_shell() {
    let tools = tool_registry(None, "minimal");
    assert_eq!(names(&tools), ["list_dir", "read_file", "write_file"]);
    let preset = load(None, "minimal").expect("minimal loads");
    assert_eq!(
        preset
            .tool_rows()
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["tool-fs"]
    );
}

#[test]
// 审批只是声明：默认 standard 里 shell 声明需要审批，但工具仍被注册。
fn standard_keeps_the_shell_approval_declaration() {
    let tools = tool_registry(None, "standard");
    assert!(tools.requires_approval("shell", &json!({})));
    assert!(!tools.is_empty());
}

#[test]
// 用户层可以把整组工具 enabled=false，同时保留该行的位置。
fn preset_layer_can_disable_a_tool_group() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "presets/standard.toml",
        r#"
[[plugins]]
id = "tool-shell"
plugin = "shell"

[plugins.config]
enabled = false
"#,
    );

    let preset = load(Some(dir.path()), "standard").expect("standard loads");
    assert!(
        preset.tool_rows().iter().any(|row| row.id == "tool-shell"),
        "the row itself stays addressable"
    );
    let tools = names(&tool_registry(Some(dir.path()), "standard"));
    assert!(
        !tools.contains(&"shell".to_string()),
        "shell must be disabled"
    );
    assert!(tools.contains(&"read_file".to_string()));
}

#[test]
// 后一层（plugins.toml）覆盖前一层：重新启用 shell 并去掉审批声明。
fn user_files_patch_earlier_layers_in_order() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "presets/standard.toml",
        r#"
[[plugins]]
id = "tool-shell"
plugin = "shell"

[plugins.config]
enabled = false
"#,
    );
    // 最后一层胜出：重新启用 shell，并去掉 standard 里默认的审批声明。
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-shell"
plugin = "shell"

[plugins.config]
enabled = true
require_approval = false
"#,
    );

    let tools = tool_registry(Some(dir.path()), "standard");
    assert!(names(&tools).contains(&"shell".to_string()));
    assert!(!tools.requires_approval("shell", &json!({})));
}

#[test]
// 行号定位只认 `id = "..."` 行：支持单引号/缩进/行尾注释，不误报其他键。
fn plugin_ids_are_located_for_source_attribution() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        "[[plugins]]\nid = \"tool-fs\"\nplugin = \"fs\"\n\n[[plugins]]\n  id = 'tool-web' # patched\nplugin = \"web_fetch\"\n",
    );
    let path = dir.path().join("plugins.toml");

    assert_eq!(locate_plugin_line(&path, "tool-fs"), Some(2));
    assert_eq!(locate_plugin_line(&path, "tool-web"), Some(6));
    assert_eq!(locate_plugin_line(&path, "tool-nope"), None);
    assert_eq!(
        locate_plugin_line(&path, "patched"),
        None,
        "a value inside a line comment is not a plugin id"
    );

    // 缺失文件安静地返回 None，加载器不应因为“定位不到”而失败。
    assert_eq!(
        locate_plugin_line(&dir.path().join("absent.toml"), "tool-fs"),
        None
    );
}

#[test]
// 自装配宿主（runtime）拿不到层路径，用 locate_failure_in_layers 把内核错误
// 映射回最窄的用户层：plugins.toml 优先于 presets/<name>.toml。
fn kernel_failures_are_located_in_the_narrowest_user_layer() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "presets/standard.toml",
        "[[plugins]]\nid = \"tool-fs\"\nplugin = \"fs\"\n\n[[plugins]]\nid = \"tool-shell\"\nplugin = \"shell\"\n",
    );
    write_file(
        dir.path(),
        "plugins.toml",
        "[[plugins]]\nid = \"tool-fs\"\nplugin = \"fs\"\n",
    );
    let config_error = |plugin: &str| KernelError::Config {
        plugin: plugin.to_string(),
        pointer: "/config/root".to_string(),
        message: "expected string".to_string(),
    };

    let (path, line) =
        locate_failure_in_layers(Some(dir.path()), "standard", &config_error("tool-fs"))
            .expect("the narrowest layer declaring the id is located");
    assert!(path.ends_with("plugins.toml"), "unexpected path: {path:?}");
    assert_eq!(line, 2);

    let (path, line) =
        locate_failure_in_layers(Some(dir.path()), "standard", &config_error("tool-shell"))
            .expect("the preset layer is located when plugins.toml lacks the id");
    assert!(
        path.ends_with("presets/standard.toml"),
        "unexpected path: {path:?}"
    );
    assert_eq!(line, 6);

    // 没有任何用户层声明该 id：不编造位置，内置层错误留给仓库修。
    assert_eq!(
        locate_failure_in_layers(Some(dir.path()), "standard", &config_error("tool-absent")),
        None
    );
    // 组合级错误（环）没有单一肇事插件。
    assert_eq!(
        locate_failure_in_layers(
            Some(dir.path()),
            "standard",
            &KernelError::Cycle("a".into())
        ),
        None
    );
    // 数据目录不存在时同样安静返回 None。
    assert_eq!(
        locate_failure_in_layers(None, "standard", &config_error("tool-fs")),
        None
    );
}

#[test]
// 非法 TOML 要报 Toml 错误，并带出用户层的绝对路径。
fn malformed_plugins_toml_is_reported_with_its_path() {
    let dir = TempDir::new().expect("temp dir");
    write_file(dir.path(), "plugins.toml", "[[plugins]\nid = \"tool-fs\"\n");

    let error = load(Some(dir.path()), "standard").expect_err("malformed TOML must fail");
    assert!(matches!(error, PresetError::Toml { .. }), "got {error:?}");
    let text = error.to_string();
    assert!(
        text.contains("plugins.toml"),
        "message lacks the file path: {text}"
    );
    assert!(
        text.contains("failed to read preset file") || text.contains("invalid preset file"),
        "unexpected message: {text}"
    );
}

#[test]
// 未知预设名必须被拒绝，不会碰文件系统。
fn unknown_preset_name_is_rejected() {
    let dir = TempDir::new().expect("temp dir");
    let error = load(None, "does-not-exist").expect_err("unknown preset must fail");
    assert!(
        matches!(error, PresetError::UnknownPreset { .. }),
        "got {error:?}"
    );
    write_file(dir.path(), "presets/does-not-exist.toml", "[[plugins]]\n");
    let error = load(Some(dir.path()), "does-not-exist").expect_err("unknown preset must fail");
    assert!(
        matches!(error, PresetError::UnknownPreset { .. }),
        "got {error:?}"
    );
}

#[test]
// 用户层可以加一行 noop：行出现在清单里但不注册任何工具。
fn noop_factory_adds_a_row_without_tools() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-noop"
plugin = "noop"
"#,
    );

    let preset = load(Some(dir.path()), "minimal").expect("minimal plus noop loads");
    assert_eq!(preset.ids(), ["tool-fs", "tool-noop"]);
    let tools = names(&tool_registry(Some(dir.path()), "minimal"));
    assert_eq!(tools, ["list_dir", "read_file", "write_file"]);
}

#[test]
// 缺用户文件时加载是 no-op，不创建任何文件或目录。
fn missing_user_files_are_a_no_op_and_create_nothing() {
    let dir = TempDir::new().expect("temp dir");
    let preset = load(Some(dir.path()), "minimal").expect("missing user files are fine");
    assert_eq!(preset.ids(), ["tool-fs"]);
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read data dir")
        .collect();
    assert!(entries.is_empty(), "loading must not create files");
}

#[test]
// 配置字段未知时由工具行工厂拒绝，错误带插件 id 与字段名。
fn bad_plugin_config_is_an_error_not_a_panic() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-shell"
plugin = "shell"

[plugins.config]
nope = 1
"#,
    );
    let error = tool_registry_result(Some(dir.path()), "standard")
        .expect_err("unknown config field must fail");
    assert!(error.contains("nope"), "{error}");
    assert!(error.contains("tool-shell"), "{error}");
}

#[test]
// 配置值类型不对同样是明确错误，不能静默生效。
fn mismatched_config_type_is_an_error() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "presets/standard.toml",
        r#"
[[plugins]]
id = "tool-fs"
plugin = "fs"

[plugins.config]
enabled = "yes"
"#,
    );
    let error = tool_registry_result(Some(dir.path()), "standard").expect_err("bad type must fail");
    assert!(error.contains("enabled"), "{error}");
    assert!(error.contains("boolean"), "{error}");
}

#[test]
// 工厂表暴露全部内置工具工厂；build_tool_plugin 对未知名字返回 None。
fn factory_registry_exposes_the_builtin_factories() {
    let registry = factory_registry();
    for name in ["agent", "fs", "run_code", "shell", "web_fetch", "noop"] {
        assert!(registry.contains(name), "missing factory {name}");
    }
    assert_eq!(
        tool_factory_names(),
        ["agent", "fs", "noop", "run_code", "shell", "web_fetch"]
    );
    assert!(build_tool_plugin("nope", &json!({}))
        .expect("unknown is not an error")
        .is_none());
    let plugin = build_tool_plugin("fs", &json!({"enabled": true}))
        .expect("valid config")
        .expect("known factory");
    assert_eq!(plugin.id(), "tool-fs");
    assert!(plugin.schema().is_some());
}

#[test]
// 两个内置 TOML 都能解析成 bundle，且行 id/kind 的划分符合预期。
fn builtin_presets_are_parseable_bundles() {
    assert_eq!(builtin_names(), ["standard", "minimal"]);
    let standard = drust_kernel::Bundle::parse(include_str!("../../../presets/standard.toml"))
        .expect("standard.toml parses as a bundle");
    assert_eq!(
        standard
            .plugins
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        [
            "tool-fs",
            "tool-agent",
            "tool-shell",
            "tool-web",
            "tool-run-code",
            "runtime-provider",
            "runtime-tools",
            "runtime-approval",
            "runtime-sandbox",
            "runtime-team",
            "runtime-policy",
            "runtime-goal",
            "runtime-interceptors",
            "runtime-prompt",
            "runtime-session",
            "runtime-workspace",
            "runtime-telemetry",
            "runtime-ptc",
            "runtime-agent",
            "runtime-projection",
            "runtime-mcp",
            "runtime-schedule",
        ]
    );
    // 工具行在前、运行时行在后；kind 区分它们由哪个装配器处理。
    assert!(standard.plugins[..5]
        .iter()
        .all(|entry| entry.kind == PluginKind::Tool));
    assert!(standard.plugins[5..]
        .iter()
        .all(|entry| entry.kind == PluginKind::Runtime));
    let minimal = drust_kernel::Bundle::parse(include_str!("../../../presets/minimal.toml"))
        .expect("minimal.toml parses as a bundle");
    assert_eq!(
        minimal
            .plugins
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ["tool-fs"]
    );
}

#[test]
// run_code 工具行默认关闭，默认工具表不变；显式启用后注册同一个 RunCodeTool
// 定义（规格与逐次审批声明都来自 drust-ptc）。
fn run_code_tool_row_is_off_by_default_and_can_be_enabled() {
    let preset = load(None, "standard").expect("standard loads");
    assert!(preset
        .tool_rows()
        .iter()
        .any(|row| row.id == "tool-run-code"));
    assert!(
        !names(&tool_registry(None, "standard")).contains(&"run_code".to_string()),
        "the default tool list must not gain run_code"
    );

    let plugin = build_tool_plugin("run_code", &json!({}))
        .expect("empty config is accepted")
        .expect("run_code factory is registered");
    assert_eq!(plugin.id(), "tool-run-code");
    let schema = plugin.schema().expect("run_code row exposes a schema");
    assert_eq!(schema["additionalProperties"], json!(false));
    assert!(schema["properties"]["enabled"].is_object());

    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-run-code"
plugin = "run_code"

[plugins.config]
enabled = true
"#,
    );
    let tools = tool_registry(Some(dir.path()), "standard");
    assert!(names(&tools).contains(&"run_code".to_string()));
    assert!(tools.requires_approval("run_code", &json!({"code": "return 1;"})));
    let spec = tools
        .specs()
        .into_iter()
        .find(|spec| spec.name == "run_code")
        .expect("run_code has a spec");
    assert_eq!(spec.schema["required"], json!(["code"]));
}

#[test]
// PresetOptions 的 name/data_dir 应等价于直接调用 load。
fn preset_options_load_the_named_builtin() {
    let preset = drust_presets::load_with(&PresetOptions::new("minimal")).expect("options load");
    assert_eq!(preset.ids(), ["tool-fs"]);

    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-shell"
plugin = "shell"
"#,
    );
    let options = PresetOptions::new("minimal").with_data_dir(dir.path());
    let preset = drust_presets::load_with(&options).expect("options with data dir load");
    assert!(preset.ids().contains(&"tool-shell"));
    assert!(names(&tool_registry(Some(dir.path()), "minimal")).contains(&"shell".to_string()));
}

#[tokio::test]
// 工具行构建出的文件工具应能真正写盘并读回内容。
async fn tools_from_a_preset_write_and_read_real_files() {
    let tools = tool_registry(None, "standard");
    let workdir = TempDir::new().expect("temp dir");
    let ctx = ToolContext::new(workdir.path().to_path_buf());

    let written = tools
        .call(
            "write_file",
            json!({"path": "nested/note.txt", "content": "alpha\nbeta\n"}),
            &ctx,
        )
        .await
        .expect("write_file call");
    assert!(!written.is_error, "{}", written.content);

    let read = tools
        .call("read_file", json!({"path": "nested/note.txt"}), &ctx)
        .await
        .expect("read_file call");
    assert!(!read.is_error, "{}", read.content);
    assert!(read.content.contains("alpha"), "{}", read.content);
    assert!(read.content.contains("beta"), "{}", read.content);
    assert!(workdir.path().join("nested/note.txt").is_file());
}

#[tokio::test]
// 用户层配置的 max_read_bytes 必须在大文件上先于工具自身上限生效。
async fn configured_read_limit_is_enforced() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "presets/standard.toml",
        r#"
[[plugins]]
id = "tool-fs"
plugin = "fs"

[plugins.config]
max_read_bytes = 4
"#,
    );
    let tools = tool_registry(Some(dir.path()), "standard");

    let workdir = TempDir::new().expect("temp dir");
    std::fs::write(workdir.path().join("big.txt"), "0123456789").expect("write big file");
    std::fs::write(workdir.path().join("small.txt"), "ok").expect("write small file");
    let ctx = ToolContext::new(workdir.path().to_path_buf());

    let big = tools
        .call("read_file", json!({"path": "big.txt"}), &ctx)
        .await
        .expect("read_file call");
    assert!(
        big.is_error,
        "the configured limit must reject big.txt: {}",
        big.content
    );
    assert!(big.content.contains("read limit"), "{}", big.content);

    let small = tools
        .call("read_file", json!({"path": "small.txt"}), &ctx)
        .await
        .expect("read_file call");
    assert!(!small.is_error, "{}", small.content);
    assert!(small.content.contains("ok"));
}

#[test]
// standard 必须包含非 critical 的 web 行，且 web_fetch schema 的关键字段不退化。
fn standard_preset_registers_web_fetch() {
    let preset = load(None, "standard").expect("standard loads");
    // 该行非 critical，但 standard 预设仍然列着它。
    assert!(preset.ids().contains(&"tool-web"));
    let specs = tool_registry(None, "standard").specs();
    let spec = specs
        .iter()
        .find(|spec| spec.name == "web_fetch")
        .expect("the standard preset registers web_fetch");
    assert_eq!(spec.schema["required"], json!(["url"]));
    assert_eq!(
        spec.schema["properties"]["max_chars"]["type"],
        json!("integer")
    );
    assert_eq!(
        spec.schema["properties"]["max_chars"]["default"],
        json!(20000)
    );
}

#[test]
// layers() 返回未合并的原始层，顺序为“内置 → presets/<name>.toml → plugins.toml”。
fn layers_return_the_raw_source_layers_in_order() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "presets/standard.toml",
        "[[plugins]]\nid = \"tool-shell\"\nplugin = \"shell\"\n",
    );
    write_file(
        dir.path(),
        "plugins.toml",
        "[[plugins]]\nid = \"tool-web\"\nplugin = \"web_fetch\"\n",
    );

    let layers = layers(Some(dir.path()), "standard").expect("layers load");
    assert_eq!(layers.len(), 3);
    // 内置 standard 层现在同时带工具行（5 条）和运行时行（17 条；
    // asker/compaction/prune/auto-title 已合并为 runtime-policy）。
    assert_eq!(layers[0].plugins.len(), 22);
    let tool_ids: Vec<&str> = layers[0]
        .plugins
        .iter()
        .filter(|entry| entry.kind == PluginKind::Tool)
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(
        tool_ids,
        [
            "tool-fs",
            "tool-agent",
            "tool-shell",
            "tool-web",
            "tool-run-code"
        ]
    );
    let runtime_ids: Vec<&str> = layers[0]
        .plugins
        .iter()
        .filter(|entry| entry.kind == PluginKind::Runtime)
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(
        runtime_ids,
        [
            "runtime-provider",
            "runtime-tools",
            "runtime-approval",
            "runtime-sandbox",
            "runtime-team",
            "runtime-policy",
            "runtime-goal",
            "runtime-interceptors",
            "runtime-prompt",
            "runtime-session",
            "runtime-workspace",
            "runtime-telemetry",
            "runtime-ptc",
            "runtime-agent",
            "runtime-projection",
            "runtime-mcp",
            "runtime-schedule",
        ]
    );
    assert_eq!(layers[1].plugins[0].id, "tool-shell");
    assert_eq!(layers[2].plugins[0].id, "tool-web");
}

#[test]
// 用户层里的 runtime 行不参与工具行构建，但 load/layers 仍原样暴露它们。
fn runtime_rows_in_user_layers_stay_out_of_the_tool_registry() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "runtime-policy"
plugin = "runtime-policy"
kind = "runtime"
critical = true

[plugins.config]
approval = "deny"
"#,
    );

    let preset = load(Some(dir.path()), "standard").expect("standard loads");
    assert_eq!(
        preset
            .tool_rows()
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        [
            "tool-fs",
            "tool-agent",
            "tool-shell",
            "tool-web",
            "tool-run-code"
        ]
    );

    // 原始层仍把它暴露给运行时装配器。
    let layers = layers(Some(dir.path()), "standard").expect("layers load");
    let row = &layers[1].plugins[0];
    assert_eq!(row.id, "runtime-policy");
    assert_eq!(row.kind, PluginKind::Runtime);
    assert_eq!(row.config, json!({"approval": "deny"}));
}

#[test]
// inactive 工具行保留在声明清单里，但不会进入工具表；重新激活后恢复。
fn inactive_tool_rows_are_kept_but_not_built() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-shell"
plugin = "shell"
inactive = true
"#,
    );

    let preset = load(Some(dir.path()), "standard").expect("standard loads");
    let shell = preset
        .rows()
        .iter()
        .find(|row| row.id == "tool-shell")
        .expect("inactive row stays in the declared rows");
    assert_eq!(shell.inactive, Some(true));
    assert!(!preset.tool_rows().iter().any(|row| row.id == "tool-shell"));
    let tools = tool_registry(Some(dir.path()), "standard");
    assert!(!names(&tools).contains(&"shell".to_string()));
    assert!(names(&tools).contains(&"read_file".to_string()));

    // 用户层显式写 inactive = false 覆盖后层补丁，行重新进入工具表。
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-shell"
plugin = "shell"
inactive = false
"#,
    );
    let tools = tool_registry(Some(dir.path()), "standard");
    assert!(names(&tools).contains(&"shell".to_string()));
}

#[test]
// 旧的分立策略行在层加载时迁移为一条 runtime-policy 行，开关映射旧 inactive。
fn legacy_policy_rows_normalize_to_one_policy_row() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "runtime-asker"
plugin = "runtime-asker"
inactive = true

[[plugins]]
id = "runtime-compaction"
plugin = "runtime-compaction"

[[plugins]]
id = "runtime-auto-title"
plugin = "runtime-auto-title"
inactive = true
"#,
    );

    let layers = layers(Some(dir.path()), "standard").expect("layers load");
    let user = &layers[1];
    assert_eq!(
        user.plugins.len(),
        1,
        "legacy rows fold into one policy row"
    );
    let row = &user.plugins[0];
    assert_eq!(row.id, "runtime-policy");
    assert_eq!(row.plugin, "runtime-policy");
    assert_eq!(row.kind, PluginKind::Runtime);
    assert_eq!(
        row.config,
        json!({"asker": false, "compaction": true, "auto_title": false})
    );
}
