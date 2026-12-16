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
    let schema = telemetry
        .schema
        .as_ref()
        .expect("runtime rows carry a schema");
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["output"]["type"], "string");
    assert!(found.report.error.is_none());
    assert!(found.report.applied.iter().any(|id| id == "tool-shell"));
    assert!(found
        .report
        .applied
        .iter()
        .any(|id| id == "runtime-telemetry"));
}

#[test]
fn every_standard_and_minimal_row_is_discoverable_with_a_schema() {
    let dir = data_dir();
    for name in ["standard", "minimal"] {
        let found = inventory(Some(dir.path()), name).expect("inventory");
        assert!(
            found.report.error.is_none(),
            "{name}: {:?}",
            found.report.error
        );
        assert!(!found.rows.is_empty(), "{name} has rows");
        for row in &found.rows {
            let schema = row
                .schema
                .as_ref()
                .unwrap_or_else(|| panic!("{name} row {} has no schema", row.id));
            assert_eq!(schema["type"], "object", "{name}/{}", row.id);
            assert_eq!(
                schema["additionalProperties"], false,
                "{name}/{} must reject unknown fields",
                row.id
            );
            assert!(
                schema["properties"].is_object(),
                "{name}/{} lacks properties",
                row.id
            );
        }
        // 清单里的每一行都应被识别：工具行通过工厂预检，runtime 行有登记 schema。
        assert_eq!(found.report.applied.len(), found.rows.len(), "{name}");
    }
}

#[test]
fn inactive_rows_are_listed_and_reported_without_being_applied() {
    let dir = data_dir();
    std::fs::write(
        dir.path().join("plugins.toml"),
        r#"
[[plugins]]
id = "runtime-telemetry"
plugin = "runtime-telemetry"
kind = "runtime"
inactive = true

[[plugins]]
id = "tool-shell"
plugin = "shell"
inactive = true
"#,
    )
    .expect("seed user layer");

    let found = inventory(Some(dir.path()), "standard").expect("inventory");
    assert!(found.report.error.is_none(), "{:?}", found.report.error);
    for id in ["runtime-telemetry", "tool-shell"] {
        let row = found
            .rows
            .iter()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("{id} stays listed"));
        assert!(row.inactive, "{id} is inactive");
        assert!(
            !found.report.applied.iter().any(|applied| applied == id),
            "{id} must not be applied while inactive"
        );
        assert!(
            found.report.inactive.iter().any(|inactive| inactive == id),
            "{id} is reported as inactive"
        );
    }
    let shell = found
        .rows
        .iter()
        .find(|row| row.id == "tool-shell")
        .expect("tool-shell");
    assert!(
        shell.schema.is_none(),
        "inactive tool rows are not built for schema discovery"
    );
}

#[test]
fn legacy_policy_rows_are_normalized_in_inventory() {
    let dir = data_dir();
    std::fs::write(
        dir.path().join("plugins.toml"),
        r#"
[[plugins]]
id = "runtime-prune"
plugin = "runtime-prune"
inactive = true
"#,
    )
    .expect("seed legacy policy row");

    let found = inventory(Some(dir.path()), "standard").expect("inventory");
    assert!(found.report.error.is_none(), "{:?}", found.report.error);
    assert!(!found.rows.iter().any(|row| row.id == "runtime-prune"));
    let policy = found
        .rows
        .iter()
        .find(|row| row.id == "runtime-policy")
        .expect("runtime-policy row");
    assert_eq!(policy.config["prune"], json!(false));
    assert!(found.report.applied.iter().any(|id| id == "runtime-policy"));
}

#[test]
fn a_runtime_row_without_a_registered_schema_is_reported() {
    let dir = data_dir();
    std::fs::write(
        dir.path().join("plugins.toml"),
        "[[plugins]]\nid = \"runtime-mystery\"\nplugin = \"runtime-mystery\"\nkind = \"runtime\"\ncritical = false\n",
    )
    .expect("seed user layer");

    let found = inventory(Some(dir.path()), "standard").expect("inventory");
    let error = found
        .report
        .error
        .expect("missing runtime schema is reported");
    assert!(error.contains("runtime-mystery"), "{error}");
    let row = found
        .rows
        .iter()
        .find(|row| row.id == "runtime-mystery")
        .expect("row stays listed");
    assert!(row.schema.is_none());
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
fn saving_a_runtime_row_patch_writes_the_user_layer() {
    let dir = data_dir();
    let patch = PluginPatch {
        id: "runtime-approval".to_string(),
        config: json!({ "approval": "deny" }),
    };
    save_plugin_patch(dir.path(), "standard", &[patch]).expect("save");
    let after = inventory(Some(dir.path()), "standard").expect("inventory");
    let approval = after
        .rows
        .iter()
        .find(|row| row.id == "runtime-approval")
        .expect("runtime-approval");
    assert_eq!(approval.config["approval"], json!("deny"));
    assert!(approval.schema.is_some(), "runtime rows stay editable");
    let text = std::fs::read_to_string(dir.path().join("plugins.toml")).expect("read layer");
    assert!(text.contains("runtime-approval"), "{text}");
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
