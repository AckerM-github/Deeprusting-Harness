//! 配置/schema 契约：standard/minimal 的每一行都可发现、有非空 schema，且
//! runtime 行配置按 schema 校验。
//!
//! 这些测试把「插件页清单」与「runtime 装配」钉在同一份 schema 上：插件页由
//! drust-presets 的 inventory 读取共享目录，runtime 由 Plugin::schema() 校验。

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use drust_kernel::Bundle;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_runtime::{Runtime, RuntimeConfig, RuntimeError};

/// 不需要网络的假 provider：装配只需要一个 provider 实例。
struct FakeProvider;

#[async_trait]
impl LlmProvider for FakeProvider {
    fn name(&self) -> &str {
        "fake"
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        _tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        Err(LlmError::Protocol("fake provider".to_string()))
    }
}

fn standard_layers(dir: &Path) -> Vec<Bundle> {
    drust_presets::layers(Some(dir), "standard").expect("built-in standard layers")
}

fn standard_merged(dir: &Path) -> Bundle {
    Bundle::merged(&standard_layers(dir)).expect("standard layers compose")
}

fn config(dir: &Path) -> RuntimeConfig {
    RuntimeConfig::new(dir).with_provider(Arc::new(FakeProvider))
}

// standard 的合计行（工具行 + runtime 行）都出现在 plugin_schemas 与 build_report
// 里，并且每一行（除内部 HostPlugin）都有非空 schema。
#[tokio::test]
async fn every_standard_row_exposes_a_schema_and_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::build(&config(dir.path()))
        .await
        .expect("standard runtime assembles");

    let merged = standard_merged(dir.path());
    let row_ids: Vec<&str> = merged.plugins.iter().map(|row| row.id.as_str()).collect();
    let schemas = runtime.plugin_schemas();
    let report = runtime.build_report();
    for id in &row_ids {
        let (_, schema) = schemas
            .iter()
            .find(|(plugin, _)| plugin == id)
            .unwrap_or_else(|| panic!("{id} is missing from plugin_schemas"));
        assert!(schema.is_some(), "{id} must expose a non-empty schema");
        assert!(
            report.applied.iter().any(|applied| applied == id),
            "{id} is missing from build_report.applied"
        );
    }
    for (id, schema) in &schemas {
        assert!(
            schema.is_some(),
            "{id} must not reach the host without a schema"
        );
    }
}

// minimal 只带 tool-fs 工具行，但能力行仍来自 standard；拼出来的运行时同样
// 每行都有 schema 且装配成功（kernel 用 schema 校验了各行现有配置）。
#[tokio::test]
async fn minimal_tool_rows_are_discoverable_and_schema_validated() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.preset = Some("minimal".to_string());

    let runtime = Runtime::build(&config)
        .await
        .expect("minimal tool preset assembles with standard runtime rows");
    let schemas = runtime.plugin_schemas();
    let (_, tool_fs) = schemas
        .iter()
        .find(|(id, _)| *id == "tool-fs")
        .expect("tool-fs is listed");
    assert!(tool_fs.is_some(), "tool-fs exposes its schema");
    for (id, schema) in &schemas {
        assert!(schema.is_some(), "{id} must expose a schema");
    }
}

// 共享目录覆盖了 standard 的全部 runtime 行；runtime 的 Plugin::schema() 与目录
// 给出同一份 schema（provider 行在有候选时有更具体的动态 schema）。
#[tokio::test]
async fn runtime_rows_use_the_shared_schema_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::build(&config(dir.path()))
        .await
        .expect("standard runtime assembles");
    let schemas = runtime.plugin_schemas();
    let catalog = drust_plugin_schema::runtime_row_schemas();
    assert!(!catalog.is_empty());
    for (plugin, expected) in &catalog {
        let Some((_, actual)) = schemas.iter().find(|(id, _)| id == plugin) else {
            // 旧的分立策略行 id 只保留在 schema 目录里做迁移/旧插件兼容；
            // standard 已合并为 runtime-policy。
            assert!(
                matches!(
                    *plugin,
                    "runtime-asker" | "runtime-compaction" | "runtime-prune" | "runtime-auto-title"
                ),
                "{plugin} is missing from the standard runtime"
            );
            continue;
        };
        let actual = actual
            .as_ref()
            .unwrap_or_else(|| panic!("{plugin} has no schema in runtime"));
        if *plugin == "runtime-provider" {
            // provider 从候选构建时会叠加 kind 的 const 与默认端点。
            let catalog_keys: std::collections::BTreeSet<&str> = expected["properties"]
                .as_object()
                .expect("catalog provider schema has properties")
                .keys()
                .map(String::as_str)
                .collect();
            let actual_keys: std::collections::BTreeSet<&str> = actual["properties"]
                .as_object()
                .expect("runtime provider schema has properties")
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(catalog_keys, actual_keys);
        } else {
            assert_eq!(actual, expected, "{plugin} schema drifted from the catalog");
        }
    }
    assert!(
        schemas
            .iter()
            .any(|(id, schema)| *id == "runtime-policy" && schema.is_some()),
        "runtime-policy must expose its schema"
    );
}

// 行配置的未知字段在装配期由 schema 拒绝（additionalProperties=false）；报错带
// 插件 id，能直接告诉用户该改哪一行。
#[tokio::test]
async fn unknown_runtime_row_fields_fail_schema_validation() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-approval"
plugin = "runtime-approval"
kind = "runtime"

[plugins.config]
approval = "deny"
mystery = true
"#,
        )
        .expect("override layer parses"),
    );

    let error = Runtime::assemble_with(&config(dir.path()), &layers)
        .await
        .expect_err("unknown runtime row field must be rejected");
    let rendered = error.to_string();
    assert!(rendered.contains("runtime-approval"), "{rendered}");
    assert!(rendered.contains("mystery"), "{rendered}");
    match &error {
        // 行工厂先按 deny_unknown_fields 拒绝，报错直接点名插件与字段。
        RuntimeError::Config { plugin, message } => {
            assert_eq!(plugin, "runtime-approval");
            assert!(message.contains("mystery"), "{message}");
        }
        // schema 校验先于 apply 时走 kernel 的配置错误。
        RuntimeError::Kernel(_) | RuntimeError::KernelAt { .. } => {}
        other => panic!("unexpected error variant: {other:?}"),
    }
}
