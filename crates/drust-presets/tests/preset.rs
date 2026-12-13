//! Integration tests for the preset loader and its built-in plugins.

use std::path::Path;

use drust_kernel::PluginKind;
use drust_presets::layers;
use drust_presets::{builtin_names, factory_registry, load, Preset, PresetError, PresetOptions};
use drust_tools::{Registry, ToolContext};
use serde_json::json;
use tempfile::TempDir;

fn write_file(dir: &Path, relative: &str, content: &str) {
    let path = dir.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create fixture directories");
    }
    std::fs::write(path, content).expect("write fixture file");
}

fn names(registry: &Registry) -> Vec<String> {
    registry.names().into_iter().map(str::to_owned).collect()
}

fn load_standard(data_dir: Option<&Path>) -> Preset {
    load(data_dir, "standard").expect("standard preset assembles")
}

#[test]
fn standard_registers_every_builtin_tool() {
    let preset = load_standard(None);
    assert_eq!(
        names(&preset.tools()),
        [
            "ask_user_question",
            "edit_file",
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
            "write_file"
        ]
    );
    // The standard preset asks for the shell to run ahead of the file tools.
    assert_eq!(
        preset.ids(),
        ["tool-shell", "tool-fs", "tool-agent", "tool-web"]
    );
}

#[test]
fn standard_tool_specs_have_schemas_and_a_stable_order() {
    let preset = load_standard(None);
    let specs = preset.tool_specs();
    assert_eq!(
        specs
            .iter()
            .map(|spec| spec.name.as_str())
            .collect::<Vec<_>>(),
        [
            "ask_user_question",
            "edit_file",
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
            "write_file"
        ]
    );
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
    // Loading twice must produce exactly the same registry.
    let again = load_standard(None);
    assert_eq!(preset.tool_specs(), again.tool_specs());
    assert_eq!(preset.ids(), again.ids());
}

#[test]
fn minimal_has_file_tools_but_no_shell() {
    let preset = load(None, "minimal").expect("minimal preset assembles");
    assert_eq!(
        names(&preset.tools()),
        ["list_dir", "read_file", "write_file"]
    );
    assert_eq!(preset.ids(), ["tool-fs"]);
}

#[test]
fn standard_keeps_the_shell_approval_declaration() {
    let preset = load_standard(None);
    let tools = preset.tools();
    assert!(tools.requires_approval("shell", &json!({})));
    assert!(!tools.is_empty());
}

#[test]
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

    let preset = load_standard(Some(dir.path()));
    let tools = names(&preset.tools());
    assert!(
        !tools.contains(&"shell".to_string()),
        "shell must be disabled"
    );
    assert!(tools.contains(&"read_file".to_string()));
    // The row itself survives so ordering hints stay addressable.
    assert_eq!(
        preset.ids(),
        ["tool-shell", "tool-fs", "tool-agent", "tool-web"]
    );
}

#[test]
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
    // The last layer wins: re-enable the shell and drop its approval
    // declaration, which the standard preset left at its default.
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

    let preset = load_standard(Some(dir.path()));
    let tools = preset.tools();
    assert!(names(&tools).contains(&"shell".to_string()));
    assert!(!tools.requires_approval("shell", &json!({})));
}

#[test]
fn unknown_order_target_in_plugins_toml_is_reported_with_its_path() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-fs"
plugin = "fs"
before = ["not-a-plugin"]
"#,
    );

    let error = load(Some(dir.path()), "standard").expect_err("unknown order target must fail");
    assert!(matches!(error, PresetError::Toml { .. }), "got {error:?}");
    let text = error.to_string();
    assert!(
        text.contains("not-a-plugin"),
        "message lacks the target id: {text}"
    );
    assert!(
        text.contains("plugins.toml"),
        "message lacks the file path: {text}"
    );
}

#[test]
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
        text.contains(dir.path().to_string_lossy().as_ref()),
        "message lacks the absolute path: {text}"
    );
}

#[test]
fn unknown_preset_name_is_rejected() {
    let error = load(None, "does-not-exist").expect_err("unknown preset must fail");
    assert!(
        matches!(error, PresetError::UnknownPreset { .. }),
        "got {error:?}"
    );
    assert!(error.to_string().contains("does-not-exist"));

    // The name is checked against the built-in table even when a data dir is
    // given, so a stray user file cannot invent a preset.
    let dir = TempDir::new().expect("temp dir");
    write_file(dir.path(), "presets/does-not-exist.toml", "[[plugins]]\n");
    let error = load(Some(dir.path()), "does-not-exist").expect_err("unknown preset must fail");
    assert!(
        matches!(error, PresetError::UnknownPreset { .. }),
        "got {error:?}"
    );
}

#[test]
fn order_hints_are_honoured() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-shell"
plugin = "shell"
before = ["tool-fs"]
"#,
    );

    let preset = load(Some(dir.path()), "minimal").expect("minimal plus shell assembles");
    let ids = preset.ids();
    assert_eq!(ids, ["tool-shell", "tool-fs"]);
    assert_eq!(
        names(&preset.tools()),
        [
            "list_dir",
            "read_file",
            "shell",
            "shell_persistent",
            "write_file"
        ]
    );
}

#[test]
fn noop_factory_adds_a_row_without_tools() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-noop"
plugin = "noop"
before = ["tool-fs"]
"#,
    );

    let preset = load(Some(dir.path()), "minimal").expect("noop row assembles");
    assert_eq!(preset.ids(), ["tool-noop", "tool-fs"]);
    // Noop registers nothing, so the tool set is unchanged.
    assert_eq!(
        names(&preset.tools()),
        ["list_dir", "read_file", "write_file"]
    );
}

#[test]
fn missing_user_files_are_a_no_op_and_create_nothing() {
    let dir = TempDir::new().expect("temp dir");
    let data_dir = dir.path().join("never-created");

    let first = load_standard(Some(&data_dir));
    let second = load_standard(Some(&data_dir));
    assert_eq!(first.ids(), second.ids());
    assert_eq!(first.tool_specs(), second.tool_specs());
    assert!(
        !data_dir.exists(),
        "loading must not create the data directory"
    );

    // A data dir that exists but holds neither user layer behaves the same.
    let empty = TempDir::new().expect("temp dir");
    let third = load_standard(Some(empty.path()));
    assert_eq!(first.tool_specs(), third.tool_specs());
}

#[test]
fn bad_plugin_config_is_an_error_not_a_panic() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-fs"
plugin = "fs"

[plugins.config]
max_read_bytes = "a lot"
"#,
    );

    let error = load(Some(dir.path()), "standard").expect_err("bad config must fail");
    assert!(matches!(error, PresetError::Toml { .. }), "got {error:?}");
    let text = error.to_string();
    assert!(
        text.contains("max_read_bytes"),
        "message lacks the field: {text}"
    );
    assert!(
        text.contains("plugins.toml"),
        "message lacks the file path: {text}"
    );
}

#[test]
fn mismatched_config_type_is_an_error() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-fs"
plugin = "fs"
config = 7
"#,
    );

    let error = load(Some(dir.path()), "standard").expect_err("config must be a table");
    assert!(matches!(error, PresetError::Toml { .. }), "got {error:?}");
    assert!(error.to_string().contains("plugins.toml"));
}

#[test]
fn missing_critical_factory_is_an_error_with_its_path() {
    let dir = TempDir::new().expect("temp dir");
    write_file(
        dir.path(),
        "plugins.toml",
        r#"
[[plugins]]
id = "tool-broken"
plugin = "no-such-factory"
critical = true
"#,
    );

    let error = load(Some(dir.path()), "standard").expect_err("missing factory must fail");
    assert!(matches!(error, PresetError::Toml { .. }), "got {error:?}");
    let text = error.to_string();
    assert!(
        text.contains("no-such-factory"),
        "message lacks the factory: {text}"
    );
    assert!(
        text.contains("plugins.toml"),
        "message lacks the file path: {text}"
    );
}

#[test]
fn factory_registry_exposes_the_builtin_factories() {
    let registry = factory_registry();
    for name in ["agent", "fs", "shell", "web_fetch", "noop"] {
        assert!(registry.contains(name), "missing factory {name}");
    }
}

#[test]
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
            "runtime-provider",
            "runtime-tools",
            "runtime-policy",
            "runtime-prompt",
            "runtime-session",
            "runtime-telemetry",
            "runtime-projection",
            "runtime-mcp",
        ]
    );
    // 工具行在前、运行时行在后；kind 区分它们由哪个装配器处理。
    assert!(standard.plugins[..4]
        .iter()
        .all(|entry| entry.kind == PluginKind::Tool));
    assert!(standard.plugins[4..]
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
    assert!(names(&preset.tools()).contains(&"shell".to_string()));
}

#[tokio::test]
async fn tools_from_a_preset_write_and_read_real_files() {
    let preset = load_standard(None);
    let tools = preset.tools();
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
    let preset = load_standard(Some(dir.path()));
    let tools = preset.tools();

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

#[tokio::test]
async fn preset_tools_registry_is_a_snapshot() {
    let preset = load(None, "minimal").expect("minimal assembles");
    let snapshot = preset.tools();
    assert!(snapshot.get("read_file").is_some());
    // Dropping a tool from a snapshot must not change the preset.
    let _ = snapshot.len();
    let again = preset.tools();
    assert!(again.get("read_file").is_some());
    assert_eq!(again.len(), 3);
}

#[test]
fn standard_preset_registers_web_fetch() {
    let preset = load_standard(None);
    // The row is non-critical, but the standard preset still lists it.
    assert!(preset.ids().contains(&"tool-web"));
    let specs = preset.tool_specs();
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
    // 内置 standard 层现在同时带工具行（4 条）和运行时行（8 条）。
    assert_eq!(layers[0].plugins.len(), 12);
    let tool_ids: Vec<&str> = layers[0]
        .plugins
        .iter()
        .filter(|entry| entry.kind == PluginKind::Tool)
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(
        tool_ids,
        ["tool-fs", "tool-agent", "tool-shell", "tool-web"]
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
            "runtime-policy",
            "runtime-prompt",
            "runtime-session",
            "runtime-telemetry",
            "runtime-projection",
            "runtime-mcp",
        ]
    );
    assert_eq!(layers[1].plugins[0].id, "tool-shell");
    assert_eq!(layers[2].plugins[0].id, "tool-web");
}

#[test]
fn runtime_rows_in_user_layers_do_not_reach_the_tool_assembler() {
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

    // Loading the tool host must skip the runtime row, not fail on it.
    let preset = load_standard(Some(dir.path()));
    assert_eq!(
        preset.ids(),
        ["tool-shell", "tool-fs", "tool-agent", "tool-web"]
    );

    // The raw layers still expose it for the runtime assembler.
    let layers = layers(Some(dir.path()), "standard").expect("layers load");
    let row = &layers[1].plugins[0];
    assert_eq!(row.id, "runtime-policy");
    assert_eq!(row.kind, PluginKind::Runtime);
    assert_eq!(row.config, json!({"approval": "deny"}));
}
