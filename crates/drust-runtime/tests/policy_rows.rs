//! 合并后的上下文策略行（runtime-policy）与旧行 id 迁移。

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use drust_agent::CompactionPolicy;
use drust_kernel::{Bundle, KernelError};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_runtime::{
    AgentService, AskerService, AutoTitleService, CompactionService, PruneService, Runtime,
    RuntimeConfig, RuntimeError, AGENT_PLUGIN_ID, POLICY_PLUGIN_ID,
};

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

fn base_config(dir: &Path) -> RuntimeConfig {
    RuntimeConfig::new(dir).with_provider(Arc::new(FakeProvider))
}

fn standard_layers(dir: &Path) -> Vec<Bundle> {
    drust_presets::layers(Some(dir), "standard").expect("built-in standard layers")
}

#[tokio::test]
async fn policy_row_provides_four_services_and_config_flags_disable_them() {
    let dir = tempfile::tempdir().unwrap();
    let config = base_config(dir.path());
    let runtime = Runtime::build(&config).await.expect("standard runtime");
    assert!(runtime.service::<AskerService>().is_some());
    assert!(runtime.service::<CompactionService>().is_some());
    assert!(runtime.service::<PruneService>().is_some());
    assert!(runtime.service::<AutoTitleService>().is_some());
    let contract = runtime
        .plugin_contracts()
        .into_iter()
        .find(|contract| contract.id == POLICY_PLUGIN_ID)
        .expect("runtime-policy contract");
    assert_eq!(contract.provides.len(), 4);
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-policy"
plugin = "runtime-policy"
kind = "runtime"

[plugins.config]
asker = false
compaction = false
auto_title = false
"#,
        )
        .expect("policy flags patch parses"),
    );
    let runtime = Runtime::assemble_with(&config, &layers)
        .await
        .expect("optional policy flags degrade");
    assert!(runtime.service::<AskerService>().is_none());
    assert!(runtime.service::<CompactionService>().is_none());
    assert!(runtime.service::<AutoTitleService>().is_none());
    assert!(
        runtime.service::<PruneService>().is_some(),
        "prune stays enabled"
    );
    assert!(runtime.service::<AgentService>().is_some());

    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-policy"
plugin = "runtime-policy"
kind = "runtime"

[plugins.config]
prune = false
"#,
        )
        .expect("prune=false patch parses"),
    );
    let error = Runtime::assemble_with(&config, &layers)
        .await
        .expect_err("prune=false must break the agent requirement");
    match error {
        RuntimeError::Kernel(KernelError::UnknownRequirement { plugin, missing }) => {
            assert_eq!(plugin, AGENT_PLUGIN_ID);
            assert_eq!(missing, "PruneService");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn legacy_policy_rows_in_a_user_layer_migrate_to_runtime_policy() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("plugins.toml"),
        r#"
[[plugins]]
id = "runtime-asker"
plugin = "runtime-asker"
kind = "runtime"
inactive = true

[[plugins]]
id = "runtime-compaction"
plugin = "runtime-compaction"
kind = "runtime"
"#,
    )
    .unwrap();
    let mut config = base_config(dir.path());
    config.asker = Some(Arc::new(drust_agent::NoUser));
    config.compaction = Some(CompactionPolicy::default());

    let runtime = Runtime::build(&config)
        .await
        .expect("legacy policy rows migrate");
    assert!(
        runtime.service::<AskerService>().is_none(),
        "old inactive asker row maps to asker = false"
    );
    assert!(
        runtime
            .service::<CompactionService>()
            .and_then(|service| service.policy)
            .is_some(),
        "active old compaction row maps to compaction = true"
    );
    assert!(runtime.service::<PruneService>().is_some());
    let ids: Vec<&str> = runtime
        .plugin_contracts()
        .iter()
        .map(|contract| contract.id)
        .collect();
    assert!(ids.contains(&POLICY_PLUGIN_ID));
    assert!(!ids.contains(&"runtime-asker"));
    assert!(!ids.contains(&"runtime-compaction"));
    assert!(runtime.build_report().applied.contains(&POLICY_PLUGIN_ID));
}
