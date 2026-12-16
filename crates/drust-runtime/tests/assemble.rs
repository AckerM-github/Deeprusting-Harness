//! 运行时装配的契约测试：全部离线，不访问网络，也不启动外部进程。

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use drust_agent::{ApprovalPolicy, CompactionPolicy, PrunePolicy, TitlePolicy};
use drust_kernel::{FailureStage, Kernel, KernelError, Mounted};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_runtime::services::LLM_SERVICE;
use drust_runtime::{
    assemble, AgentPlugin, AgentService, ApprovalMode, ApprovalPlugin, ApprovalService,
    AskerService, AutoTitleService, CompactionService, LlmService, ModelInfoService, PromptPlugin,
    PromptService, ProviderPlugin, PrunePlugin, PruneService, Runtime, RuntimeConfig, RuntimeError,
    SandboxPlugin, SandboxService, SessionService, ToolsPlugin, ToolsService, AGENT_PLUGIN_ID,
    APPROVAL_PLUGIN_ID, APPROVAL_TIMEOUT, PROMPT_PLUGIN_ID, PROVIDER_PLUGIN_ID, PRUNE_PLUGIN_ID,
    SANDBOX_PLUGIN_ID, TOOLS_PLUGIN_ID,
};
use drust_sandbox::SandboxMode;
use drust_session::EventKind;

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

/// 空配置必须得到与内置工具集完全相同的工具集合。
///
/// 这里不写死数量：内置工具集是 drust-tools-builtin 的事实，运行时只负责原样
/// 装配，所以两边必须逐名相等（数量随内置工具增减，断言只比名字）。
fn builtin_tool_names() -> Vec<String> {
    let mut registry = drust_tools::Registry::new();
    drust_tools_builtin::register_builtin(&mut registry).unwrap();
    registry.names().into_iter().map(str::to_string).collect()
}

/// 不指定会话 id：让 runtime 自己新建一个会话，测试不关心具体 id。
fn base_config(dir: &Path) -> RuntimeConfig {
    RuntimeConfig::new(dir).with_provider(Arc::new(FakeProvider))
}

fn tools(runtime: &Runtime) -> drust_runtime::drust_tools::Registry {
    runtime
        .service::<ToolsService>()
        .expect("ToolsService")
        .registry()
}

fn provider(runtime: &Runtime) -> Arc<dyn LlmProvider> {
    runtime
        .service::<LlmService>()
        .expect("LlmService")
        .0
        .clone()
}

// 空配置：工具集与内置工具集逐名一致，provider 原样保留，默认不装沙箱。
#[tokio::test]
async fn empty_config_assembles_every_builtin_tool() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = assemble(&base_config(dir.path())).await.unwrap();

    assert_eq!(provider(&runtime).name(), "fake");
    let expected = builtin_tool_names();
    assert_eq!(tools(&runtime).names(), expected);
    assert!(tools(&runtime).names().contains(&"read_file"));
    assert!(runtime
        .service::<SandboxService>()
        .expect("SandboxService")
        .sandbox
        .is_none());
}

// minimal preset 只安装三个文件系统工具，不装 shell 等其它能力。
#[tokio::test]
async fn the_minimal_preset_only_installs_the_fs_tools() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.preset = Some("minimal".to_string());

    let runtime = assemble(&config).await.unwrap();

    assert_eq!(
        tools(&runtime).names(),
        vec!["list_dir", "read_file", "write_file"]
    );
}

// danger-full-access 不安装任何沙箱，保持与过去一致的行为。
#[tokio::test]
async fn danger_full_access_installs_no_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.sandbox = SandboxMode::DangerFullAccess;

    let runtime = assemble(&config).await.unwrap();

    assert!(runtime
        .service::<SandboxService>()
        .expect("SandboxService")
        .sandbox
        .is_none());
}

// Windows：workspace-write 安装平台沙箱，名字与模式都要对得上。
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
        .service::<SandboxService>()
        .expect("SandboxService")
        .sandbox
        .clone()
        .expect("workspace-write must install a sandbox");

    assert_eq!(sandbox.name(), "windows-sandbox");
    assert!(sandbox.mode().is_workspace_write());
}

// 非 Windows：workspace-write 降级为路径守卫，而不是静默放行。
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
        .service::<SandboxService>()
        .expect("SandboxService")
        .sandbox
        .clone()
        .expect("workspace-write must fall back to the path guard");

    assert_eq!(sandbox.name(), "path-guard");
    assert!(sandbox.mode().is_workspace_write());
}

// 三档审批模式映射到对应的 ApprovalPolicy；Ask 必须仍然带默认超时，不能被静默降级。
#[tokio::test]
async fn approval_modes_map_to_the_expected_policies() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());

    config.approval = ApprovalMode::Allow;
    assert!(matches!(config.approval_policy(), ApprovalPolicy::Allow));
    let runtime = assemble(&config).await.unwrap();
    assert!(matches!(
        runtime
            .service::<ApprovalService>()
            .expect("ApprovalService")
            .policy,
        ApprovalPolicy::Allow
    ));

    config.approval = ApprovalMode::Deny;
    assert!(matches!(config.approval_policy(), ApprovalPolicy::Deny));
    let runtime = assemble(&config).await.unwrap();
    assert!(matches!(
        runtime
            .service::<ApprovalService>()
            .expect("ApprovalService")
            .policy,
        ApprovalPolicy::Deny
    ));

    config.approval = ApprovalMode::Ask;
    match config.approval_policy() {
        ApprovalPolicy::Ask { timeout, .. } => {
            assert_eq!(timeout, Some(APPROVAL_TIMEOUT));
        }
        _ => panic!("ask must stay ask"),
    }
}

// 插件声明了未挂载的依赖时，kernel 报 UnknownRequirement 并指出是哪一行缺什么。
#[tokio::test]
async fn a_plugin_with_a_missing_requirement_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let config = base_config(dir.path());

    let error = Kernel::builder()
        .mount(Mounted::bare(AgentPlugin::build(&config)))
        .build()
        .unwrap_err();

    match error {
        KernelError::UnknownRequirement { plugin, missing } => {
            assert_eq!(plugin, AGENT_PLUGIN_ID);
            assert_eq!(missing, LLM_SERVICE.name());
        }
        other => panic!("unexpected kernel error: {other}"),
    }
}

// 故意打乱挂载顺序：实际应用顺序只由 requires 决定。
#[tokio::test]
async fn the_kernel_applies_plugins_in_dependency_order() {
    let dir = tempfile::tempdir().unwrap();
    let config = base_config(dir.path());
    let provider = config.provider.clone().unwrap();
    let tools = ToolsPlugin;
    let prompt = PromptPlugin::build(&config);
    let approval = ApprovalPlugin::new(ApprovalService {
        policy: config.approval_policy(),
    });
    let sandbox = SandboxPlugin::new(SandboxService { sandbox: None });
    let prune = PrunePlugin::new(PruneService {
        policy: config.prune,
    });
    let agent = AgentPlugin::build(&config);

    // 故意把挂载顺序打乱：依赖顺序必须由 requires 决定，而不是由挂载顺序。
    let kernel = Kernel::builder()
        .mount(Mounted::bare(drust_presets::HostPlugin))
        .mount(Mounted::bare(agent))
        .mount(Mounted::bare(prompt))
        .mount(Mounted::bare(prune))
        .mount(Mounted::bare(sandbox))
        .mount(Mounted::bare(approval))
        .mount(Mounted::bare(tools))
        .mount(Mounted::bare(ProviderPlugin::new(
            provider,
            ModelInfoService::new("fake", config.model.clone()),
        )))
        .build()
        .unwrap();

    let applied: Vec<&str> = kernel.applied().to_vec();
    assert_eq!(
        applied,
        vec![
            drust_presets::HOST_PLUGIN_ID,
            PROVIDER_PLUGIN_ID,
            TOOLS_PLUGIN_ID,
            PROMPT_PLUGIN_ID,
            APPROVAL_PLUGIN_ID,
            SANDBOX_PLUGIN_ID,
            PRUNE_PLUGIN_ID,
            AGENT_PLUGIN_ID,
        ]
    );
}

// dispose 之后四个运行时服务全部取不到，不允许把状态泄漏给下一次装配。
#[tokio::test]
async fn dispose_clears_every_runtime_service() {
    let dir = tempfile::tempdir().unwrap();
    let config = base_config(dir.path());
    let provider = config.provider.clone().unwrap();
    let tools = ToolsPlugin;
    let prompt = PromptPlugin::build(&config);
    let approval = ApprovalPlugin::new(ApprovalService {
        policy: config.approval_policy(),
    });
    let sandbox = SandboxPlugin::new(SandboxService { sandbox: None });
    let prune = PrunePlugin::new(PruneService {
        policy: config.prune,
    });
    let agent = AgentPlugin::build(&config);

    let mut kernel = Kernel::builder()
        .mount(Mounted::bare(drust_presets::HostPlugin))
        .mount(Mounted::bare(ProviderPlugin::new(
            provider,
            ModelInfoService::new("fake", config.model.clone()),
        )))
        .mount(Mounted::bare(tools))
        .mount(Mounted::bare(approval))
        .mount(Mounted::bare(sandbox))
        .mount(Mounted::bare(prune))
        .mount(Mounted::bare(agent))
        .mount(Mounted::bare(prompt))
        .build()
        .unwrap();

    assert!(kernel.get::<LlmService>().is_some());
    assert!(kernel.get::<ToolsService>().is_some());
    assert!(kernel.get::<ApprovalService>().is_some());
    assert!(kernel.get::<SandboxService>().is_some());
    assert!(kernel.get::<PruneService>().is_some());
    assert!(kernel.get::<PromptService>().is_some());
    assert!(kernel.get::<AgentService>().is_some());

    kernel.dispose();

    assert!(kernel.get::<LlmService>().is_none());
    assert!(kernel.get::<ToolsService>().is_none());
    assert!(kernel.get::<ApprovalService>().is_none());
    assert!(kernel.get::<SandboxService>().is_none());
    assert!(kernel.get::<PruneService>().is_none());
    assert!(kernel.get::<PromptService>().is_none());
    assert!(kernel.get::<AgentService>().is_none());
}

// 打开 subagents 后工具集恰好多出 subagent 与 team 两个，名字与数量都校验。
#[tokio::test]
async fn subagents_add_the_two_team_tools() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.subagents = true;

    let runtime = assemble(&config).await.unwrap();
    let registry = tools(&runtime);
    let names = registry.names();

    assert_eq!(names.len(), builtin_tool_names().len() + 2);
    assert!(names.contains(&"subagent"));
    assert!(names.contains(&"team"));
}

// 打开 async_agents 时用五个异步工具替换阻塞式 subagent，team 批量工具保留。
#[tokio::test]
async fn async_agents_replace_the_blocking_subagent_tool() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.subagents = true;
    config.async_agents = true;

    let runtime = assemble(&config).await.unwrap();
    let registry = tools(&runtime);
    let names = registry.names();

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

// 默认系统提示与 turn context 都被渲染出来，并带上工作目录与本地时间。
#[tokio::test]
async fn default_prompts_are_rendered() {
    let dir = tempfile::tempdir().unwrap();

    let runtime = assemble(&base_config(dir.path())).await.unwrap();

    let prompt = runtime.service::<PromptService>().expect("PromptService");
    let system = prompt.system.clone().expect("a default system prompt");
    assert!(system.contains("DeepRusting"));
    let turn = prompt.turn_context.clone().expect("a default turn context");
    assert!(turn.contains("Current working directory:"));
    assert!(turn.contains("Local time:"));
}

// plan_mode 在自定义系统提示之后追加计划模式段落与 exit_plan_mode 提示。
#[tokio::test]
async fn plan_mode_changes_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.plan_mode = true;
    config.system = Some("be brief".to_string());

    let runtime = assemble(&config).await.unwrap();

    let system = runtime
        .service::<PromptService>()
        .expect("PromptService")
        .system
        .clone()
        .expect("a system prompt");
    assert!(system.starts_with("be brief"));
    assert!(system.contains("计划模式"));
    assert!(system.contains("exit_plan_mode"));
}

// 压缩、自动标题、裁剪三份策略原样带进 runtime，装配不得改写。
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

    assert_eq!(
        runtime
            .service::<CompactionService>()
            .expect("CompactionService")
            .policy,
        config.compaction
    );
    assert_eq!(
        runtime
            .service::<AutoTitleService>()
            .expect("AutoTitleService")
            .policy,
        config.auto_title
    );
    assert_eq!(
        runtime
            .service::<PruneService>()
            .expect("PruneService")
            .policy,
        config.prune
    );
    assert!(runtime.service::<AskerService>().is_some());
}

// 没有 provider 时装配失败并报 MissingProvider，而不是跑到第一次模型调用才炸。
#[tokio::test]
async fn a_config_without_a_provider_fails() {
    let dir = tempfile::tempdir().unwrap();

    let error = assemble(&RuntimeConfig::new(dir.path())).await.unwrap_err();

    assert!(matches!(error, RuntimeError::MissingProvider));
}

// mcp.toml 语法损坏是 runtime-mcp（critical=false）的工厂失败：记录进
// BuildReport 并继续装配，错误信息必须带文件路径方便定位。
#[tokio::test]
async fn a_broken_mcp_file_is_reported_with_its_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("mcp.toml"), "[[servers]]\nname = 1\n").unwrap();

    let runtime = assemble(&base_config(dir.path()))
        .await
        .expect("a non-critical MCP factory failure must not abort assembly");
    let report = runtime.build_report();
    let failure = report
        .failed
        .iter()
        .find(|failure| failure.id == "runtime-mcp")
        .expect("runtime-mcp is reported as failed");
    assert_eq!(failure.stage, FailureStage::Factory);
    assert!(failure.error.contains("mcp.toml"), "{}", failure.error);
    assert!(
        runtime.mcp_host().is_none(),
        "a failed MCP factory must not leave a McpService behind"
    );
}

// 没有 mcp.toml 时 MCP host 仍然存在，只是 0 个 server、状态为空。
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

// 起不来的 MCP server 在 startup=warn 下状态可见，但不使整个装配失败。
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

// MCP host 归 runtime-mcp 插件所有：启动期的状态转换由装配层写进会话日志。
#[tokio::test]
async fn mcp_state_transitions_are_written_to_the_session_log() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("mcp.toml"),
        "startup = \"warn\"\n[[servers]]\nname = \"broken\"\ncommand = \"drust-no-such-binary-8f3a\"\n",
    )
    .unwrap();
    let mut runtime = assemble(&base_config(dir.path())).await.unwrap();
    let mcp = runtime.mcp_host().expect("runtime-mcp provides McpService");
    assert_eq!(mcp.0.server_count(), 1);

    let writer = runtime.take_session_writer().expect("session writer");
    let session_id = writer.session_id().clone();
    drop(writer);
    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), &session_id)
        .expect("session readable");
    let states: Vec<&str> = loaded
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::McpServer(data) => Some(data.state.as_str()),
            _ => None,
        })
        .collect();
    assert!(states.contains(&"starting"), "states: {states:?}");
    assert!(states.contains(&"failed"), "states: {states:?}");
    let failed = loaded
        .events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::McpServer(data) if data.state == "failed" => Some(data),
            _ => None,
        })
        .expect("failed transition is logged");
    assert_eq!(failed.server, "broken");
    assert!(
        failed
            .detail
            .as_deref()
            .is_some_and(|detail| !detail.is_empty()),
        "the failure reason is part of the mcp.server event"
    );
}
