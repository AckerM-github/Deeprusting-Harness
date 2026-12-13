//! 运行时装配的契约测试：全部离线，不访问网络，也不启动外部进程。

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use drust_agent::{ApprovalPolicy, CompactionPolicy, PrunePolicy, TitlePolicy};
use drust_kernel::{Kernel, KernelError, Mounted};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_runtime::{
    assemble, ApprovalMode, LlmService, PolicyPlugin, PolicyService, PromptPlugin, PromptService,
    ProviderPlugin, RuntimeConfig, RuntimeError, ToolsPlugin, ToolsService, APPROVAL_TIMEOUT,
    POLICY_PLUGIN_ID, PROMPT_PLUGIN_ID, PROVIDER_PLUGIN_ID, TOOLS_PLUGIN_ID,
};
use drust_sandbox::SandboxMode;

/// 不需要真实网络的假 provider：任何请求都直接失败。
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

/// 空配置必须得到与 `builtin_registry` 完全相同的工具集合。
///
/// 这里不写死数量：内置工具集是 drust-tools-builtin 的事实，运行时只负责原样
/// 装配，所以两边必须逐名相等（当前仓库有 13 个，含 `shell_persistent`）。
fn builtin_tool_names() -> Vec<String> {
    drust_tools_builtin::builtin_registry()
        .unwrap()
        .names()
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// 不指定会话 id：让 runtime 自己新建一个会话，测试不关心具体 id。
fn base_config(dir: &Path) -> RuntimeConfig {
    RuntimeConfig::new(dir).with_provider(Arc::new(FakeProvider))
}

#[tokio::test]
async fn empty_config_assembles_the_twelve_builtin_tools() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = assemble(&base_config(dir.path())).await.unwrap();

    assert_eq!(runtime.provider.name(), "fake");
    let expected = builtin_tool_names();
    assert_eq!(runtime.tools.names(), expected);
    assert!(runtime.tools.names().contains(&"read_file"));
    assert!(runtime.sandbox.is_none());
}

#[tokio::test]
async fn the_minimal_preset_only_installs_the_fs_tools() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.preset = Some("minimal".to_string());

    let runtime = assemble(&config).await.unwrap();

    assert_eq!(
        runtime.tools.names(),
        vec!["list_dir", "read_file", "write_file"]
    );
}

#[tokio::test]
async fn danger_full_access_installs_no_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.sandbox = SandboxMode::DangerFullAccess;

    let runtime = assemble(&config).await.unwrap();

    assert!(runtime.sandbox.is_none());
}

#[cfg(windows)]
#[tokio::test]
async fn workspace_write_installs_the_windows_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.sandbox = SandboxMode::WorkspaceWrite {
        root: dir.path().to_path_buf(),
    };

    let runtime = assemble(&config).await.unwrap();
    let sandbox = runtime
        .sandbox
        .expect("workspace-write must install a sandbox");

    assert_eq!(sandbox.name(), "windows-sandbox");
    assert!(sandbox.mode().is_workspace_write());
}

#[cfg(not(windows))]
#[tokio::test]
async fn workspace_write_installs_the_path_guard_off_windows() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.sandbox = SandboxMode::WorkspaceWrite {
        root: dir.path().to_path_buf(),
    };

    let runtime = assemble(&config).await.unwrap();
    let sandbox = runtime
        .sandbox
        .expect("workspace-write must fall back to the path guard");

    assert_eq!(sandbox.name(), "path-guard");
    assert!(sandbox.mode().is_workspace_write());
}

#[tokio::test]
async fn approval_modes_map_to_the_expected_policies() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());

    config.approval = ApprovalMode::Allow;
    assert!(matches!(config.approval_policy(), ApprovalPolicy::Allow));
    let runtime = assemble(&config).await.unwrap();
    assert!(matches!(runtime.approval, ApprovalPolicy::Allow));

    config.approval = ApprovalMode::Deny;
    assert!(matches!(config.approval_policy(), ApprovalPolicy::Deny));
    let runtime = assemble(&config).await.unwrap();
    assert!(matches!(runtime.approval, ApprovalPolicy::Deny));

    config.approval = ApprovalMode::Ask;
    match config.approval_policy() {
        ApprovalPolicy::Ask { timeout, .. } => {
            assert_eq!(timeout, Some(APPROVAL_TIMEOUT));
        }
        _ => panic!("ask must stay ask"),
    }
}

#[tokio::test]
async fn a_plugin_with_a_missing_requirement_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let config = base_config(dir.path());
    let provider = config.provider.clone().unwrap();
    let policy = PolicyPlugin::build(&config).unwrap();
    let prompt = PromptPlugin::build(&config);

    let error = Kernel::builder()
        .mount(Mounted::bare(ProviderPlugin::new(provider)))
        .mount(Mounted::bare(policy))
        .mount(Mounted::bare(prompt))
        .build()
        .unwrap_err();

    match error {
        KernelError::UnknownRequirement { plugin, missing } => {
            assert_eq!(plugin, POLICY_PLUGIN_ID);
            assert_eq!(missing, TOOLS_PLUGIN_ID);
        }
        other => panic!("unexpected kernel error: {other}"),
    }
}

#[tokio::test]
async fn the_kernel_applies_plugins_in_dependency_order() {
    let dir = tempfile::tempdir().unwrap();
    let config = base_config(dir.path());
    let provider = config.provider.clone().unwrap();
    let tools = ToolsPlugin::build(&config, &provider).await.unwrap();
    let policy = PolicyPlugin::build(&config).unwrap();
    let prompt = PromptPlugin::build(&config);

    // 故意把挂载顺序打乱：依赖顺序必须由 requires 决定，而不是由挂载顺序。
    let kernel = Kernel::builder()
        .mount(Mounted::bare(policy))
        .mount(Mounted::bare(prompt))
        .mount(Mounted::bare(tools))
        .mount(Mounted::bare(ProviderPlugin::new(provider)))
        .build()
        .unwrap();

    let applied: Vec<&str> = kernel.applied().to_vec();
    assert_eq!(
        applied,
        vec![
            PROVIDER_PLUGIN_ID,
            TOOLS_PLUGIN_ID,
            POLICY_PLUGIN_ID,
            PROMPT_PLUGIN_ID,
        ]
    );
}

#[tokio::test]
async fn dispose_clears_every_runtime_service() {
    let dir = tempfile::tempdir().unwrap();
    let config = base_config(dir.path());
    let provider = config.provider.clone().unwrap();
    let tools = ToolsPlugin::build(&config, &provider).await.unwrap();
    let policy = PolicyPlugin::build(&config).unwrap();
    let prompt = PromptPlugin::build(&config);

    let mut kernel = Kernel::builder()
        .mount(Mounted::bare(ProviderPlugin::new(provider)))
        .mount(Mounted::bare(tools))
        .mount(Mounted::bare(policy))
        .mount(Mounted::bare(prompt))
        .build()
        .unwrap();

    assert!(kernel.get::<LlmService>().is_some());
    assert!(kernel.services().get::<ToolsService>().is_some());
    assert!(kernel.get::<PolicyService>().is_some());
    assert!(kernel.get::<PromptService>().is_some());

    kernel.dispose();

    assert!(kernel.get::<LlmService>().is_none());
    assert!(kernel.services().get::<ToolsService>().is_none());
    assert!(kernel.get::<PolicyService>().is_none());
    assert!(kernel.get::<PromptService>().is_none());
}

#[tokio::test]
async fn subagents_add_the_two_team_tools() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.subagents = true;

    let runtime = assemble(&config).await.unwrap();
    let names = runtime.tools.names();

    assert_eq!(names.len(), builtin_tool_names().len() + 2);
    assert!(names.contains(&"subagent"));
    assert!(names.contains(&"team"));
}

#[tokio::test]
async fn async_agents_replace_the_blocking_subagent_tool() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.subagents = true;
    config.async_agents = true;

    let runtime = assemble(&config).await.unwrap();
    let names = runtime.tools.names();

    // 五个异步工具 + 仍然保留的同步 `team` 批量工具。
    assert_eq!(names.len(), builtin_tool_names().len() + 6);
    for expected in [
        "spawn_agent",
        "wait_agent",
        "list_agents",
        "send_message",
        "interrupt_agent",
        "team",
    ] {
        assert!(names.contains(&expected), "{expected} is missing");
    }
    assert!(
        !names.contains(&"subagent"),
        "the blocking tool must be gone"
    );
}

#[tokio::test]
async fn default_prompts_are_rendered() {
    let dir = tempfile::tempdir().unwrap();

    let runtime = assemble(&base_config(dir.path())).await.unwrap();

    let system = runtime.system.expect("a default system prompt");
    assert!(system.contains("DeepRusting"));
    let turn = runtime.turn_context.expect("a default turn context");
    assert!(turn.contains("Current working directory:"));
    assert!(turn.contains("Local time:"));
}

#[tokio::test]
async fn plan_mode_changes_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.plan_mode = true;
    config.system = Some("be brief".to_string());

    let runtime = assemble(&config).await.unwrap();

    let system = runtime.system.expect("a system prompt");
    assert!(system.starts_with("be brief"));
    assert!(system.contains("计划模式"));
    assert!(system.contains("exit_plan_mode"));
}

#[tokio::test]
async fn policies_are_carried_into_the_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.compaction = Some(CompactionPolicy {
        threshold_tokens: 1,
        ..CompactionPolicy::default()
    });
    config.auto_title = Some(TitlePolicy::default());
    config.prune = PrunePolicy {
        threshold_chars: 64,
        head_chars: 32,
        tail_chars: 16,
    };

    let runtime = assemble(&config).await.unwrap();

    assert_eq!(runtime.compaction, config.compaction);
    assert_eq!(runtime.auto_title, config.auto_title);
    assert_eq!(runtime.prune, config.prune);
}

#[tokio::test]
async fn a_config_without_a_provider_fails() {
    let dir = tempfile::tempdir().unwrap();

    let error = assemble(&RuntimeConfig::new(dir.path())).await.unwrap_err();

    assert!(matches!(error, RuntimeError::MissingProvider));
}

#[tokio::test]
async fn a_broken_mcp_file_is_reported_with_its_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("mcp.toml"), "[[servers]]\nname = 1\n").unwrap();

    let error = assemble(&base_config(dir.path())).await.unwrap_err();

    match error {
        RuntimeError::Mcp(message) => assert!(message.contains("mcp.toml"), "{message}"),
        other => panic!("unexpected error: {other}"),
    }
}

#[tokio::test]
async fn without_an_mcp_file_the_host_exists_with_no_servers() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = assemble(&base_config(dir.path())).await.unwrap();

    let mcp = runtime
        .mcp_host()
        .expect("the standard preset provides an McpService");
    assert_eq!(mcp.0.server_count(), 0);
    assert!(mcp.0.status().is_empty());
}

#[tokio::test]
async fn an_mcp_server_that_cannot_start_is_visible_but_does_not_fail_assembly() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("mcp.toml"),
        "startup = \"warn\"\n[[servers]]\nname = \"broken\"\ncommand = \"drust-no-such-binary-8f3a\"\n",
    )
    .unwrap();

    let runtime = assemble(&base_config(dir.path())).await.unwrap();

    let mcp = runtime.mcp_host().expect("mcp service");
    let status = mcp.0.status();
    assert_eq!(status.len(), 1);
    assert_eq!(status[0].name, "broken");
    assert_eq!(status[0].tool_count, 0);
    assert!(
        !matches!(status[0].state, drust_mcp::ServerState::Ready),
        "a missing binary must not be ready: {:?}",
        status[0].state
    );
}
