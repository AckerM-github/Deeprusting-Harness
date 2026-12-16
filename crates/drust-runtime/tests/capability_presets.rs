//! 能力预设与 inactive 行：预设可以停用/覆盖 runtime 行，inactive 行在运行时被跳过。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use drust_kernel::Bundle;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_runtime::drust_schedule::ScheduleService;
use drust_runtime::drust_team::TeamService;
use drust_runtime::{
    AgentService, GoalService, InterceptorService, McpService, ModelInfoService, PtcService,
    Runtime, RuntimeConfig, RuntimeError, SessionHandle, SessionService, TelemetryService,
    ToolsService, WorkspaceService,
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

fn inactive_team(enabled: bool) -> Bundle {
    Bundle::parse(&format!(
        r#"
[[plugins]]
id = "runtime-team"
plugin = "runtime-team"
kind = "runtime"
inactive = {enabled}
"#
    ))
    .expect("team inactive patch parses")
}

#[tokio::test]
async fn inactive_rows_are_skipped_and_later_layers_can_reactivate_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.subagents = true;

    let mut disabled_layers = standard_layers(dir.path());
    disabled_layers.push(inactive_team(true));
    let disabled = Runtime::assemble_with(&config, &disabled_layers)
        .await
        .expect("a runtime with an inactive team row assembles");
    assert!(
        disabled.service::<TeamService>().is_none(),
        "the inactive runtime-team row must not provide TeamService"
    );
    assert!(
        !disabled
            .service::<ToolsService>()
            .expect("ToolsService")
            .registry()
            .names()
            .contains(&"subagent"),
        "the inactive team row must not register delegation tools"
    );
    assert!(!disabled.build_report().applied.contains(&"runtime-team"));
    assert!(disabled
        .build_report()
        .inactive
        .contains(&"runtime-team".to_string()));

    let mut enabled_layers = standard_layers(dir.path());
    enabled_layers.push(inactive_team(true));
    enabled_layers.push(inactive_team(false));
    let enabled = Runtime::assemble_with(&config, &enabled_layers)
        .await
        .expect("a later layer can reactivate the team row");
    assert!(enabled.service::<TeamService>().is_some());
    assert!(enabled
        .service::<ToolsService>()
        .expect("ToolsService")
        .registry()
        .names()
        .contains(&"subagent"));
}

#[tokio::test]
async fn an_inactive_required_row_keeps_the_missing_service_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-session"
plugin = "runtime-session"
kind = "runtime"
inactive = true
"#,
        )
        .expect("session inactive patch parses"),
    );

    let error = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect_err("an inactive session row is treated as absent");
    match error {
        RuntimeError::MissingService { service, row } => {
            assert_eq!(service, "SessionService");
            assert_eq!(row, "runtime-session");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn a_non_standard_preset_can_toggle_and_patch_runtime_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("presets")).unwrap();
    std::fs::write(
        dir.path().join("presets").join("minimal.toml"),
        r#"
[[plugins]]
id = "runtime-team"
plugin = "runtime-team"
kind = "runtime"
inactive = true

[[plugins]]
id = "runtime-session"
plugin = "runtime-session"
kind = "runtime"

[plugins.config]
backend = "memory"
"#,
    )
    .unwrap();
    let mut config = base_config(dir.path());
    config.preset = Some("minimal".to_string());
    config.subagents = true;

    let runtime = Runtime::build(&config)
        .await
        .expect("minimal preset with runtime patches assembles");
    assert!(
        runtime.service::<TeamService>().is_none(),
        "the selected preset can disable a standard capability row"
    );
    let tools = runtime
        .service::<ToolsService>()
        .expect("ToolsService")
        .registry();
    assert_eq!(
        tools.names(),
        vec!["list_dir", "read_file", "write_file"],
        "minimal still selects only file tools"
    );
    assert!(
        runtime.service::<TelemetryService>().is_some(),
        "standard runtime baseline remains when the preset only patches capabilities"
    );
    assert!(runtime.service::<AgentService>().is_some());
    assert!(
        !dir.path().join("sessions").exists(),
        "the selected preset can patch runtime-session config to the memory backend"
    );
}

#[tokio::test]
async fn minimal_preset_only_inherits_the_core_runtime_rows() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.preset = Some("minimal".to_string());
    config.subagents = true;
    config.mcp = true;

    let runtime = Runtime::build(&config).await.expect("minimal builds");
    let runtime_rows: BTreeSet<&str> = runtime
        .plugin_contracts()
        .iter()
        .map(|contract| contract.id)
        .filter(|id| id.starts_with("runtime-"))
        .collect();
    let expected: BTreeSet<&str> = [
        "runtime-provider",
        "runtime-tools",
        "runtime-approval",
        "runtime-sandbox",
        "runtime-policy",
        "runtime-prompt",
        "runtime-session",
        "runtime-telemetry",
        "runtime-agent",
        "runtime-projection",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        runtime_rows, expected,
        "minimal must not inherit standard's optional runtime capabilities"
    );

    assert!(runtime.service::<AgentService>().is_some());
    assert!(runtime.service::<SessionService>().is_some());
    assert!(runtime.service::<SessionHandle>().is_some());
    assert!(runtime.service::<ModelInfoService>().is_some());
    assert!(runtime.service::<TelemetryService>().is_some());
    assert!(runtime.service::<TeamService>().is_none());
    assert!(runtime.service::<WorkspaceService>().is_none());
    assert!(runtime.service::<GoalService>().is_none());
    assert!(runtime.service::<McpService>().is_none());
    assert!(runtime.service::<PtcService>().is_none());
    assert!(runtime.service::<InterceptorService>().is_none());
    assert!(runtime.service::<ScheduleService>().is_none());
    let tools = runtime
        .service::<ToolsService>()
        .expect("ToolsService")
        .registry();
    assert_eq!(tools.names(), vec!["list_dir", "read_file", "write_file"]);
}
