//! runtime / presets 的类型化服务契约测试。
//!
//! 验证 standard 的每条 runtime 行都按目标表声明 `provides`，工具行与
//! runtime 行按 ServiceKey 声明依赖，且同一服务类型只由一个插件提供。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use drust_kernel::{Bundle, PluginContract, ServiceKey};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_presets::TOOL_HOST_SERVICE;
use drust_runtime::drust_team::TeamService;
use drust_runtime::services::{
    AGENT_SERVICE, APPROVAL_SERVICE, ASKER_SERVICE, AUTO_TITLE_SERVICE, COMPACTION_SERVICE,
    GOAL_SERVICE, INTERCEPTOR_SERVICE, LLM_SERVICE, MCP_SERVICE, MODEL_INFO_SERVICE,
    PROJECTION_SERVICE, PROMPT_SERVICE, PRUNE_SERVICE, PTC_SERVICE, SANDBOX_SERVICE,
    SCHEDULE_SERVICE, SESSION_HANDLE_SERVICE, SESSION_SERVICE, SUBAGENT_HOOKS_SERVICE,
    TEAM_SERVICE, TELEMETRY_SERVICE, TOOLS_SERVICE, WORKSPACE_SERVICE,
};
use drust_runtime::{
    LlmService, ModelInfoService, Runtime, RuntimeConfig, SessionHandle, SubagentHooksService,
    ToolsService,
};

/// 不访问网络的假 provider；装配只需要一个已注入的 provider 实例。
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

fn config(dir: &Path) -> RuntimeConfig {
    let mut config = RuntimeConfig::new(dir).with_provider(Arc::new(FakeProvider));
    config.workspace_diff = false;
    config.subagents = true;
    config
}

fn standard_layers(dir: &Path) -> Vec<Bundle> {
    drust_presets::layers(Some(dir), "standard").expect("built-in standard layers")
}

fn contract<'a>(contracts: &'a [PluginContract], id: &str) -> &'a PluginContract {
    contracts
        .iter()
        .find(|contract| contract.id == id)
        .unwrap_or_else(|| panic!("missing plugin contract for {id}"))
}

fn assert_keys(actual: &[ServiceKey], expected: &[ServiceKey], label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: {actual:?}");
    for key in expected {
        assert!(
            actual.contains(key),
            "{label} is missing {}: {actual:?}",
            key.name()
        );
    }
}

#[tokio::test]
async fn standard_rows_declare_the_expected_service_contracts() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::assemble_with(&config(dir.path()), &standard_layers(dir.path()))
        .await
        .expect("standard runtime assembles");
    let contracts = runtime.plugin_contracts();

    // 类型化只读访问器：服务按类型取回，未注册的类型返回 None。
    assert!(runtime.service::<LlmService>().is_some());
    assert!(runtime.service::<ModelInfoService>().is_some());
    assert!(runtime.service::<SessionHandle>().is_some());
    assert!(runtime.service::<SubagentHooksService>().is_some());
    assert!(runtime.service::<ToolsService>().is_some());
    struct NotRegisteredService;
    assert!(runtime.service::<NotRegisteredService>().is_none());

    // HostPlugin 提供 ToolHost；内部插件不在插件页列 schema，但契约诊断可见。
    assert_keys(
        contract(&contracts, "preset-host").provides,
        &[TOOL_HOST_SERVICE],
        "preset-host provides",
    );

    // 工具行只注册工具，不提供服务；它们都依赖 ToolHost。
    for id in [
        "tool-fs",
        "tool-agent",
        "tool-shell",
        "tool-web",
        "tool-run-code",
    ] {
        let row = contract(&contracts, id);
        assert!(row.provides.is_empty(), "{id} should not provide services");
        assert_keys(
            row.requires,
            &[TOOL_HOST_SERVICE],
            &format!("{id} requires"),
        );
    }

    let expected_runtime: Vec<(&str, Vec<ServiceKey>)> = vec![
        ("runtime-provider", vec![LLM_SERVICE, MODEL_INFO_SERVICE]),
        ("runtime-tools", vec![TOOLS_SERVICE]),
        ("runtime-approval", vec![APPROVAL_SERVICE]),
        ("runtime-sandbox", vec![SANDBOX_SERVICE]),
        ("runtime-team", vec![TEAM_SERVICE]),
        (
            "runtime-policy",
            vec![
                ASKER_SERVICE,
                COMPACTION_SERVICE,
                PRUNE_SERVICE,
                AUTO_TITLE_SERVICE,
            ],
        ),
        ("runtime-goal", vec![GOAL_SERVICE]),
        ("runtime-interceptors", vec![INTERCEPTOR_SERVICE]),
        ("runtime-prompt", vec![PROMPT_SERVICE]),
        (
            "runtime-session",
            vec![SESSION_SERVICE, SESSION_HANDLE_SERVICE],
        ),
        ("runtime-workspace", vec![WORKSPACE_SERVICE]),
        (
            "runtime-telemetry",
            vec![TELEMETRY_SERVICE, SUBAGENT_HOOKS_SERVICE],
        ),
        ("runtime-ptc", vec![PTC_SERVICE]),
        ("runtime-agent", vec![AGENT_SERVICE]),
        ("runtime-projection", vec![PROJECTION_SERVICE]),
        ("runtime-mcp", vec![MCP_SERVICE]),
        ("runtime-schedule", vec![SCHEDULE_SERVICE]),
    ];
    for (id, keys) in expected_runtime {
        assert_keys(
            contract(&contracts, id).provides,
            &keys,
            &format!("{id} provides"),
        );
    }

    // 依赖声明按服务契约，而不是 plugin id。
    assert_keys(
        contract(&contracts, "runtime-tools").requires,
        &[TOOL_HOST_SERVICE],
        "runtime-tools requires",
    );
    assert_keys(
        contract(&contracts, "runtime-mcp").requires,
        &[TOOL_HOST_SERVICE],
        "runtime-mcp requires",
    );
    assert_keys(
        contract(&contracts, "runtime-team").requires,
        &[
            LLM_SERVICE,
            MODEL_INFO_SERVICE,
            SESSION_HANDLE_SERVICE,
            TOOLS_SERVICE,
            APPROVAL_SERVICE,
            SANDBOX_SERVICE,
        ],
        "runtime-team requires",
    );
    assert_keys(
        contract(&contracts, "runtime-team").optional_requires,
        &[MCP_SERVICE, INTERCEPTOR_SERVICE, SUBAGENT_HOOKS_SERVICE],
        "runtime-team optional",
    );
    assert_keys(
        contract(&contracts, "runtime-session").requires,
        &[MODEL_INFO_SERVICE],
        "runtime-session requires",
    );
    assert_keys(
        contract(&contracts, "runtime-telemetry").requires,
        &[MODEL_INFO_SERVICE, SESSION_HANDLE_SERVICE],
        "runtime-telemetry requires",
    );
    assert_keys(
        contract(&contracts, "runtime-goal").requires,
        &[SESSION_SERVICE],
        "runtime-goal requires",
    );
    assert_keys(
        contract(&contracts, "runtime-goal").optional_requires,
        &[],
        "runtime-goal optional",
    );
    assert_keys(
        contract(&contracts, "runtime-ptc").requires,
        &[TOOLS_SERVICE],
        "runtime-ptc requires",
    );
    assert_keys(
        contract(&contracts, "runtime-ptc").optional_requires,
        &[TEAM_SERVICE, MCP_SERVICE],
        "runtime-ptc optional",
    );
    assert_keys(
        contract(&contracts, "runtime-agent").requires,
        &[
            LLM_SERVICE,
            MODEL_INFO_SERVICE,
            TOOLS_SERVICE,
            PROMPT_SERVICE,
            APPROVAL_SERVICE,
            SANDBOX_SERVICE,
            PRUNE_SERVICE,
        ],
        "runtime-agent requires",
    );
    assert_keys(
        contract(&contracts, "runtime-agent").optional_requires,
        &[
            TELEMETRY_SERVICE,
            ASKER_SERVICE,
            COMPACTION_SERVICE,
            AUTO_TITLE_SERVICE,
            TEAM_SERVICE,
            PTC_SERVICE,
            MCP_SERVICE,
            INTERCEPTOR_SERVICE,
        ],
        "runtime-agent optional",
    );

    // 内核保证提供方不重复；这里再从诊断视图确认一次。
    let mut seen = HashSet::new();
    for item in &contracts {
        for key in item.provides {
            assert!(
                seen.insert(key.type_id()),
                "service {} is provided twice",
                key.name()
            );
        }
    }
}

#[tokio::test]
async fn runtime_team_contract_tracks_the_subagents_switch() {
    let dir = tempfile::tempdir().unwrap();
    let mut off = RuntimeConfig::new(dir.path()).with_provider(Arc::new(FakeProvider));
    off.subagents = false;
    let runtime = Runtime::assemble_with(&off, &standard_layers(dir.path()))
        .await
        .expect("subagents=false runtime builds");
    assert!(
        contract(&runtime.plugin_contracts(), "runtime-team")
            .provides
            .is_empty(),
        "an inactive TeamPlugin must not declare TeamService"
    );
    assert!(runtime.service::<TeamService>().is_none());

    let mut on = off;
    on.subagents = true;
    let runtime = Runtime::assemble_with(&on, &standard_layers(dir.path()))
        .await
        .expect("subagents=true runtime builds");
    assert_keys(
        contract(&runtime.plugin_contracts(), "runtime-team").provides,
        &[TEAM_SERVICE],
        "runtime-team provides",
    );
    assert!(runtime.service::<TeamService>().is_some());
}
