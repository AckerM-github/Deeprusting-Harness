//! 插件清单与用户层补丁的集成测试：只读读取、schema 透出、写回后能被下一次加载看到。

use drust_presets::{inventory, save_plugin_patch, PluginPatch};
use serde_json::json;

/// 建一个空数据目录；内置预设本身即可装配，所以不需要任何用户文件。
fn data_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("temp dir")
}

#[test]
fn inventory_lists_tool_and_runtime_rows_with_schemas() {
    let dir = data_dir();
    let found = inventory(Some(dir.path()), "standard").expect("inventory");
    assert_eq!(found.preset, "standard");
    let shell = found
        .rows
        .iter()
        .find(|row| row.id == "tool-shell")
        .expect("tool-shell");
    assert_eq!(shell.kind, "tool");
    assert!(shell.schema.is_some(), "tool rows carry a schema");
    let telemetry = found
        .rows
        .iter()
        .find(|row| row.id == "runtime-telemetry")
        .expect("runtime row");
    assert_eq!(telemetry.kind, "runtime");
    assert!(telemetry.schema.is_none());
    assert!(found.report.error.is_none());
    assert!(found.report.applied.iter().any(|id| id == "tool-shell"));
}

#[test]
fn saving_a_patch_writes_the_user_layer_and_takes_effect() {
    let dir = data_dir();
    let patch = PluginPatch {
        id: "tool-shell".to_string(),
        config: json!({ "require_approval": false }),
    };
    let path = save_plugin_patch(dir.path(), "standard", &[patch]).expect("save");
    assert_eq!(path, dir.path().join("plugins.toml"));
    let text = std::fs::read_to_string(&path).expect("read layer");
    assert!(text.contains("[[plugins]]"), "{text}");
    assert!(text.contains("tool-shell"), "{text}");

    let after = inventory(Some(dir.path()), "standard").expect("inventory");
    let shell = after
        .rows
        .iter()
        .find(|row| row.id == "tool-shell")
        .expect("tool-shell");
    assert_eq!(shell.config["require_approval"], json!(false));
}

#[test]
fn saving_keeps_rows_that_were_already_in_the_file() {
    let dir = data_dir();
    let seed = [
        "[[plugins]]",
        "id = \"tool-custom\"",
        "plugin = \"noop\"",
        "critical = false",
    ]
    .join("\n");
    std::fs::write(dir.path().join("plugins.toml"), seed).expect("seed");

    let patch = PluginPatch {
        id: "tool-shell".to_string(),
        config: json!({ "require_approval": false }),
    };
    save_plugin_patch(dir.path(), "standard", &[patch]).expect("save");
    let text = std::fs::read_to_string(dir.path().join("plugins.toml")).expect("read");
    assert!(text.contains("tool-custom"), "{text}");
    assert!(text.contains("tool-shell"), "{text}");

    let after = inventory(Some(dir.path()), "standard").expect("inventory");
    assert!(after.rows.iter().any(|row| row.id == "tool-custom"));
    let shell = after
        .rows
        .iter()
        .find(|row| row.id == "tool-shell")
        .expect("tool-shell");
    assert_eq!(shell.config["require_approval"], json!(false));
}

#[test]
fn an_unknown_id_is_rejected_without_touching_the_file() {
    let dir = data_dir();
    let patch = PluginPatch {
        id: "tool-nope".to_string(),
        config: json!({}),
    };
    let error = save_plugin_patch(dir.path(), "standard", &[patch]).expect_err("must reject");
    assert!(error.to_string().contains("unknown plugin id"), "{error}");
    assert!(!dir.path().join("plugins.toml").exists());
}
