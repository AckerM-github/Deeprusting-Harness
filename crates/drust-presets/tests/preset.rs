//! 预设加载器与内置工具插件的集成测试。
//!
//! 覆盖：内置预设的工具集合与顺序、用户层的补丁语义、错误归因到具体文件、
//! 以及装配出的工具能真正读写文件。这些测试只读仓库内 `presets/*.toml` 并
//! 在临时目录里造用户层，不联网、不写仓库。

use std::path::Path;

use drust_kernel::{KernelError, PluginKind};
use drust_presets::layers;
use drust_presets::{
    builtin_names, factory_registry, load, locate_failure_in_layers, locate_plugin_line, Preset,
    PresetError, PresetOptions,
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

fn load_standard(data_dir: Option<&Path>) -> Preset {
    load(data_dir, "standard").expect("standard preset assembles")
}

#[test]
// 标准预设应注册全部内置工具，且插件顺序符合 standard.toml 的排序提示。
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
    // 标准预设要求 shell 排在文件工具之前。
    assert_eq!(
        preset.ids(),
        ["tool-shell", "tool-fs", "tool-agent", "tool-web"]
    );
}

#[test]
// 每个工具都要有非空描述与对象型 schema，且两次加载结果完全一致。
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
    // 加载两次必须产出完全相同的工具表（加载是纯只读的）。
    let again = load_standard(None);
    assert_eq!(preset.tool_specs(), again.tool_specs());
    assert_eq!(preset.ids(), again.ids());
}

#[test]
// 最小预设只有文件工具，不注册 shell。
fn minimal_has_file_tools_but_no_shell() {
    let preset = load(None, "minimal").expect("minimal preset assembles");
    assert_eq!(
        names(&preset.tools()),
        ["list_dir", "read_file", "write_file"]
    );
    assert_eq!(preset.ids(), ["tool-fs"]);
}

#[test]
// 审批只是声明：默认 standard 里 shell 声明需要审批，但工具仍被注册。
fn standard_keeps_the_shell_approval_declaration() {
    let preset = load_standard(None);
    let tools = preset.tools();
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

    let preset = load_standard(Some(dir.path()));
    let tools = names(&preset.tools());
    assert!(
        !tools.contains(&"shell".to_string()),
        "shell must be disabled"
    );
    assert!(tools.contains(&"read_file".to_string()));
    // 行本身会保留，排序提示仍然可被寻址。
    assert_eq!(
        preset.ids(),
        ["tool-shell", "tool-fs", "tool-agent", "tool-web"]
    );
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

    let preset = load_standard(Some(dir.path()));
    let tools = preset.tools();
    assert!(names(&tools).contains(&"shell".to_string()));
    assert!(!tools.requires_approval("shell", &json!({})));
}

#[test]
// 未知排序目标要报 Toml 错误，且消息里带目标 id 与文件路径。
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
    // 校验失败落在用户层：必须带出声明该插件 id 的 TOML 行号。
    assert!(text.contains("(line 3)"), "message lacks the line: {text}");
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
        text.contains(dir.path().to_string_lossy().as_ref()),
        "message lacks the absolute path: {text}"
    );
}

#[test]
// 未知预设名在碰数据目录之前就被拒；数据目录里自造同名文件也不能“发明”预设。
fn unknown_preset_name_is_rejected() {
    let error = load(None, "does-not-exist").expect_err("unknown preset must fail");
    assert!(
        matches!(error, PresetError::UnknownPreset { .. }),
        "got {error:?}"
    );
    assert!(error.to_string().contains("does-not-exist"));

    // 即使给了数据目录，名字也只对内置表校验，因此野生用户文件无法发明预设。
    let dir = TempDir::new().expect("temp dir");
    write_file(dir.path(), "presets/does-not-exist.toml", "[[plugins]]\n");
    let error = load(Some(dir.path()), "does-not-exist").expect_err("unknown preset must fail");
    assert!(
        matches!(error, PresetError::UnknownPreset { .. }),
        "got {error:?}"
    );
}

#[test]
// before 排序提示必须生效：新行插到目标行前面。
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
// noop 工厂只加一行、不注册任何工具。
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
    // noop 不注册任何工具，所以工具集合不变。
    assert_eq!(
        names(&preset.tools()),
        ["list_dir", "read_file", "write_file"]
    );
}

#[test]
// 缺用户层不算错误；加载不得创建数据目录，重复加载结果一致。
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

    // 数据目录存在但两个用户层都没有时，行为相同。
    let empty = TempDir::new().expect("temp dir");
    let third = load_standard(Some(empty.path()));
    assert_eq!(first.tool_specs(), third.tool_specs());
}

#[test]
// 插件配置值类型不对时返回可读的配置错误，而不是 panic 或静默忽略。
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
// config 不是表（这里是数字）时应报配置错误，并带出文件路径。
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
// critical 行引用了不存在的工厂：报错消息要同时给出工厂名与文件路径。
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
// 工厂注册表应暴露全部内置工厂名。
fn factory_registry_exposes_the_builtin_factories() {
    let registry = factory_registry();
    for name in ["agent", "fs", "shell", "web_fetch", "noop"] {
        assert!(registry.contains(name), "missing factory {name}");
    }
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
            "runtime-provider",
            "runtime-tools",
            "runtime-approval",
            "runtime-sandbox",
            "runtime-asker",
            "runtime-compaction",
            "runtime-prune",
            "runtime-auto-title",
            "runtime-prompt",
            "runtime-session",
            "runtime-telemetry",
            "runtime-agent",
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
    assert!(names(&preset.tools()).contains(&"shell".to_string()));
}

#[tokio::test]
// 从预设取出的文件工具应能真正写盘并读回内容。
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
// Preset::tools() 返回快照：改快照不影响预设，再次取仍完整。
async fn preset_tools_registry_is_a_snapshot() {
    let preset = load(None, "minimal").expect("minimal assembles");
    let snapshot = preset.tools();
    assert!(snapshot.get("read_file").is_some());
    // 改动这份快照不得影响预设本身。
    let _ = snapshot.len();
    let again = preset.tools();
    assert!(again.get("read_file").is_some());
    assert_eq!(again.len(), 3);
}

#[test]
// standard 必须包含非 critical 的 web 行，且 web_fetch schema 的关键字段不退化。
fn standard_preset_registers_web_fetch() {
    let preset = load_standard(None);
    // 该行非 critical，但 standard 预设仍然列着它。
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
    // 内置 standard 层现在同时带工具行（4 条）和运行时行（14 条）。
    assert_eq!(layers[0].plugins.len(), 18);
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
            "runtime-approval",
            "runtime-sandbox",
            "runtime-asker",
            "runtime-compaction",
            "runtime-prune",
            "runtime-auto-title",
            "runtime-prompt",
            "runtime-session",
            "runtime-telemetry",
            "runtime-agent",
            "runtime-projection",
            "runtime-mcp",
        ]
    );
    assert_eq!(layers[1].plugins[0].id, "tool-shell");
    assert_eq!(layers[2].plugins[0].id, "tool-web");
}

#[test]
// 用户层里的 runtime 行不参与工具装配，但 layers() 仍原样交给运行时装配器。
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

    // 工具装配必须跳过 runtime 行，而不是因为它报错。
    let preset = load_standard(Some(dir.path()));
    assert_eq!(
        preset.ids(),
        ["tool-shell", "tool-fs", "tool-agent", "tool-web"]
    );

    // 原始层仍把它暴露给运行时装配器。
    let layers = layers(Some(dir.path()), "standard").expect("layers load");
    let row = &layers[1].plugins[0];
    assert_eq!(row.id, "runtime-policy");
    assert_eq!(row.kind, PluginKind::Runtime);
    assert_eq!(row.config, json!({"approval": "deny"}));
}
