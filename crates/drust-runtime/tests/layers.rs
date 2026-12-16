//! 能力层的契约测试：内置 standard 层之上追加、覆盖、删除运行时行。
//!
//! 这些是 B2 的验收点：later layer 能改运行时行配置、未知工厂按 critical
//! 决定失败或跳过、删掉 runtime-telemetry 行仍能跑完一轮、删掉 runtime-session
//! 行必须明确报缺 SessionService。全部离线，不访问网络。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use drust_agent::{ApprovalPolicy, BudgetLimits, CompactionPolicy, NoUser, TitlePolicy};
use drust_kernel::{Bundle, BundleError, KernelError};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall, Usage};
use drust_runtime::drust_team::TeamService;
use drust_runtime::services::{APPROVAL_SERVICE, MCP_SERVICE, PRUNE_SERVICE, SANDBOX_SERVICE};
use drust_runtime::{
    AgentService, ApprovalService, AskerService, AutoTitleService, CompactionService, GoalService,
    Runtime, RuntimeConfig, RuntimeError, SandboxService, SessionService, TelemetryService,
    ToolsService, AGENT_PLUGIN_ID, APPROVAL_PLUGIN_ID, GOAL_PLUGIN_ID, MCP_PLUGIN_ID,
    POLICY_PLUGIN_ID, PTC_PLUGIN_ID, SANDBOX_PLUGIN_ID, SESSION_PLUGIN_ID, TEAM_PLUGIN_ID,
    TELEMETRY_PLUGIN_ID,
};
use drust_session::{FinishReason, RunStatus, TurnReason};

/// 不接网络的 provider：任何请求都直接失败。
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

/// 按脚本回答的 provider：用来证明删掉遥测行后一轮仍能跑完。
struct Scripted {
    replies: Mutex<VecDeque<ModelReply>>,
}

impl Scripted {
    fn new(replies: Vec<ModelReply>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
        }
    }
}

#[async_trait]
impl LlmProvider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        let reply = self
            .replies
            .lock()
            .map_err(|_| LlmError::Protocol("scripted provider poisoned".into()))?
            .pop_front()
            .ok_or_else(|| LlmError::Protocol("no scripted reply left".into()))?;
        let _ = tx.send(LlmEvent::TextDelta(reply.text.clone())).await;
        Ok(reply)
    }
}

fn reply(text: &str) -> ModelReply {
    ModelReply {
        text: text.to_string(),
        reasoning: String::new(),
        tool_calls: Vec::new(),
        finish_reason: FinishReason::Stop,
        usage: Some(Usage {
            input_tokens: 3,
            output_tokens: 2,
        }),
    }
}

/// 记录每次请求并依次吐出脚本回复的 provider；用来断言配置真的进了请求。
struct Capture {
    replies: Mutex<VecDeque<ModelReply>>,
    requests: Mutex<Vec<ModelRequest>>,
}

impl Capture {
    fn new(replies: Vec<ModelReply>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

#[async_trait]
impl LlmProvider for Capture {
    fn name(&self) -> &str {
        "capture"
    }

    async fn stream(
        &self,
        request: ModelRequest,
        tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        self.requests.lock().expect("requests lock").push(request);
        let reply = self
            .replies
            .lock()
            .map_err(|_| LlmError::Protocol("capture provider poisoned".into()))?
            .pop_front()
            .ok_or_else(|| LlmError::Protocol("no scripted reply left".into()))?;
        let _ = tx.send(LlmEvent::TextDelta(reply.text.clone())).await;
        Ok(reply)
    }
}

fn tool_call_reply(name: &str, arguments: &str) -> ModelReply {
    ModelReply {
        text: String::new(),
        reasoning: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_1".to_string(),
            name: name.to_string(),
            arguments: arguments.to_string(),
        }],
        finish_reason: FinishReason::ToolCalls,
        usage: Some(Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

fn base_config(dir: &Path) -> RuntimeConfig {
    RuntimeConfig::new(dir).with_provider(Arc::new(FakeProvider))
}

fn scripted_config(dir: &Path) -> RuntimeConfig {
    RuntimeConfig::new(dir).with_provider(Arc::new(Scripted::new(vec![reply("ok")])))
}

/// 内置 standard 能力层（不含任何用户层）。
fn standard_layers(dir: &Path) -> Vec<Bundle> {
    drust_presets::layers(Some(dir), "standard").expect("built-in standard layers")
}

/// 把标准层折成一份 bundle，方便删行。
fn standard_merged(dir: &Path) -> Bundle {
    Bundle::merged(&standard_layers(dir)).expect("standard layers compose")
}

fn without_row(bundle: Bundle, id: &str) -> Bundle {
    Bundle {
        plugins: bundle
            .plugins
            .into_iter()
            .filter(|row| row.id != id)
            .collect(),
    }
}

fn tools(runtime: &Runtime) -> drust_runtime::drust_tools::Registry {
    runtime
        .service::<ToolsService>()
        .expect("ToolsService")
        .registry()
}

fn agent(runtime: &Runtime) -> Arc<dyn drust_agent::Agent> {
    runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .clone()
}

/// 标准层只给默认策略：不追加时审批是放行。
#[tokio::test]
async fn the_standard_layers_leave_the_approval_at_allow() {
    let dir = tempfile::tempdir().unwrap();

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &standard_layers(dir.path()))
        .await
        .expect("standard layers assemble");

    assert!(matches!(
        runtime
            .service::<ApprovalService>()
            .expect("ApprovalService")
            .policy
            .clone(),
        ApprovalPolicy::Allow
    ));
}

/// 追加层按 id 打补丁：runtime-approval 行的 config 改掉审批档位。
#[tokio::test]
async fn a_later_layer_patches_the_policy_row() {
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
"#,
        )
        .expect("approval override layer parses"),
    );

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect("patched layers assemble");

    assert!(matches!(
        runtime
            .service::<ApprovalService>()
            .expect("ApprovalService")
            .policy
            .clone(),
        ApprovalPolicy::Deny
    ));
}

/// critical 的未知工厂必须让装配失败，错误里带上行 id 与工厂名。
#[tokio::test]
async fn an_unknown_critical_runtime_row_fails_the_build() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-mystery"
plugin = "runtime-mystery"
kind = "runtime"
critical = true
"#,
        )
        .expect("unknown critical layer parses"),
    );

    let error = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect_err("an unknown critical factory must abort");

    match error {
        RuntimeError::Bundle(BundleError::MissingFactory { id, plugin }) => {
            assert_eq!(id, "runtime-mystery");
            assert_eq!(plugin, "runtime-mystery");
        }
        other => panic!("unexpected error: {other}"),
    }
}

/// 非 critical 的未知工厂只记警告并跳过，其余行照常装配。
#[tokio::test]
async fn an_unknown_optional_runtime_row_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-mystery"
plugin = "runtime-mystery"
kind = "runtime"
"#,
        )
        .expect("unknown optional layer parses"),
    );

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect("a non-critical unknown row must be skipped");

    assert!(
        runtime.service::<TelemetryService>().is_some(),
        "the other runtime rows still build"
    );
    assert!(!tools(&runtime).names().is_empty());
}

/// 验收 (a)：删掉 runtime-telemetry 行后没有遥测 hooks，但一轮照样跑完，
/// 会话日志里有完整的 run.finished，也没有创建 traces/usage 账本。
#[tokio::test]
async fn a_runtime_without_the_telemetry_row_still_runs_a_turn() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = without_row(standard_merged(dir.path()), TELEMETRY_PLUGIN_ID);

    let mut runtime = Runtime::assemble_with(&scripted_config(dir.path()), &[bundle])
        .await
        .expect("layers without telemetry assemble");
    assert!(runtime.service::<TelemetryService>().is_none());
    assert!(runtime.hooks().is_none());

    let mut writer = runtime
        .take_session_writer()
        .expect("assembly opens one session");
    let session_id = writer.session_id().clone();
    let agent = agent(&runtime);

    let result = agent
        .run(&mut writer, "hello")
        .await
        .expect("a turn must still run without telemetry");
    assert!(matches!(result.status, RunStatus::Completed));
    assert_eq!(result.final_text, "ok");
    drop(writer);

    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), &session_id)
        .expect("the session log is readable");
    let names: Vec<&str> = loaded
        .events
        .iter()
        .map(|event| event.kind.name())
        .collect();
    assert!(names.contains(&"run.finished"), "log: {names:?}");
    assert!(names.contains(&"assistant.message"), "log: {names:?}");
    assert!(!dir.path().join("traces").exists());
    assert!(!dir.path().join("usage").exists());
}

/// runtime-agent 行被删掉后不能再静默用旧路径跑：装配必须报缺 AgentService。
#[tokio::test]
async fn removing_the_agent_row_reports_missing_agent_service() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = without_row(standard_merged(dir.path()), AGENT_PLUGIN_ID);

    let error = Runtime::assemble_with(&base_config(dir.path()), &[bundle])
        .await
        .expect_err("a runtime without an agent service must fail");

    match error {
        RuntimeError::MissingService { service, row } => {
            assert_eq!(service, "AgentService");
            assert_eq!(row, AGENT_PLUGIN_ID);
        }
        other => panic!("unexpected error: {other}"),
    }
}

/// agent 行装配出的循环必须拿到 RuntimeConfig 的系统提示、计划模式与步数上限。
#[tokio::test]
async fn the_agent_uses_system_plan_mode_and_limits_from_config() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Capture::new(vec![tool_call_reply("no_such_tool", "{}")]));
    let mut config = RuntimeConfig::new(dir.path()).with_provider(provider.clone());
    config.system = Some("be brief".to_string());
    config.plan_mode = true;
    config.limits = BudgetLimits {
        max_steps: Some(1),
        ..BudgetLimits::default()
    };

    let mut runtime = Runtime::build(&config).await.unwrap();
    let mut writer = runtime.take_session_writer().unwrap();
    let result = agent(&runtime)
        .run(&mut writer, "hello")
        .await
        .expect("turn runs");

    let requests = provider.requests();
    assert_eq!(
        requests.len(),
        1,
        "the step limit stops before a second call"
    );
    let system = requests[0].system.clone().expect("system prompt");
    assert!(system.starts_with("be brief"), "{system}");
    assert!(system.contains("计划模式"), "{system}");
    assert_eq!(
        result.reason,
        TurnReason::MaxSteps { limit: 1 },
        "the configured step limit must reach the loop"
    );
    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), writer.session_id())
        .expect("session readable");
    assert!(
        loaded
            .events
            .iter()
            .any(|event| event.kind.name() == "plan.mode"),
        "plan mode must be recorded"
    );
}

/// PTC 开关经由 RuntimeConfig 进 agent 行：模型只看到 run_code。
#[tokio::test]
async fn the_agent_uses_ptc_from_config() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Capture::new(vec![reply("ok")]));
    let mut config = RuntimeConfig::new(dir.path()).with_provider(provider.clone());
    config.ptc = true;

    let mut runtime = Runtime::build(&config).await.unwrap();
    let mut writer = runtime.take_session_writer().unwrap();
    agent(&runtime)
        .run(&mut writer, "hello")
        .await
        .expect("turn runs");

    let requests = provider.requests();
    let names: Vec<&str> = requests[0]
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert_eq!(names, vec!["run_code"], "ptc hides every other tool");
}

/// 验收 (b)：删掉 runtime-session 行后不能静默继续，必须报缺 SessionService。
#[tokio::test]
async fn removing_the_session_row_reports_missing_session_service() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = without_row(standard_merged(dir.path()), SESSION_PLUGIN_ID);

    let error = Runtime::assemble_with(&base_config(dir.path()), &[bundle])
        .await
        .expect_err("a runtime without a session service must fail");

    match error {
        RuntimeError::MissingService { service, row } => {
            assert_eq!(service, "SessionService");
            // 报错必须指出缺的是哪一类装配职责，不然只能靠人猜预设文件。
            assert_eq!(row, "runtime-session");
        }
        other => panic!("unexpected error: {other}"),
    }
}

/// 显式删掉一条工具行：它的工具从最终工具表里消失，其余工具不受影响。
#[tokio::test]
async fn removing_a_tool_row_removes_its_tools() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = without_row(standard_merged(dir.path()), "tool-shell");
    let runtime = Runtime::assemble_with(&base_config(dir.path()), &[bundle])
        .await
        .expect("without tool-shell still assembles");

    assert!(!tools(&runtime).names().contains(&"shell"));
    assert!(!tools(&runtime).names().contains(&"shell_persistent"));
    assert!(tools(&runtime).names().contains(&"read_file"));
}

/// 非 critical 工具行（web / run_code）删掉后只少自己的工具，装配不失败。
#[tokio::test]
async fn removing_non_critical_tool_rows_degrades_without_failing() {
    for (row, tool) in [("tool-web", "web_fetch"), ("tool-run-code", "run_code")] {
        let dir = tempfile::tempdir().unwrap();
        let bundle = without_row(standard_merged(dir.path()), row);
        let runtime = Runtime::assemble_with(&base_config(dir.path()), &[bundle])
            .await
            .unwrap_or_else(|error| panic!("removing {row} must still assemble: {error}"));
        assert!(
            !tools(&runtime).names().contains(&tool),
            "{tool} must be gone"
        );
        assert!(tools(&runtime).names().contains(&"read_file"));
    }
}

/// 工具行挂在主 kernel 上，plugin_schemas() 能看到它们与自己的配置 schema。
#[tokio::test]
async fn plugin_schemas_include_tool_rows() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::build(&base_config(dir.path()))
        .await
        .expect("standard runtime");
    let schemas = runtime.plugin_schemas();

    for id in ["tool-fs", "tool-shell", "tool-agent", "tool-web"] {
        let (_, schema) = schemas
            .iter()
            .find(|(plugin, _)| *plugin == id)
            .unwrap_or_else(|| panic!("missing schema for {id}"));
        assert!(schema.is_some(), "{id} must expose its schema");
    }
    assert!(
        schemas.iter().any(|(plugin, _)| *plugin == "runtime-agent"),
        "runtime rows stay visible too"
    );
}

/// 用户层通过数据目录 patch 工具行：禁用 shell 组后工具表里不再有 shell。
#[tokio::test]
async fn a_data_dir_preset_layer_can_disable_a_tool_group() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("presets")).unwrap();
    std::fs::write(
        dir.path().join("presets/standard.toml"),
        r#"
[[plugins]]
id = "tool-shell"
plugin = "shell"

[plugins.config]
enabled = false
"#,
    )
    .unwrap();

    let runtime = Runtime::build(&base_config(dir.path()))
        .await
        .expect("patched standard runtime");
    assert!(!tools(&runtime).names().contains(&"shell"));
    assert!(tools(&runtime).names().contains(&"read_file"));
}

/// 未知排序目标明确报错并定位到用户层文件与行号。
#[tokio::test]
async fn an_unknown_order_target_is_reported_with_its_file_and_line() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("plugins.toml"),
        "[[plugins]]\nid = \"tool-fs\"\nplugin = \"fs\"\nbefore = [\"not-a-plugin\"]\n",
    )
    .unwrap();

    let error = Runtime::build(&base_config(dir.path()))
        .await
        .expect_err("unknown order target must fail");
    match error {
        RuntimeError::KernelAt {
            failure,
            path,
            line,
        } => {
            assert!(path.ends_with("plugins.toml"), "{path:?}");
            assert_eq!(line, 2);
            match *failure {
                KernelError::UnknownOrderTarget { plugin, target } => {
                    assert_eq!(plugin, "tool-fs");
                    assert_eq!(target, "not-a-plugin");
                }
                other => panic!("unexpected kernel error: {other}"),
            }
        }
        other => panic!("unexpected error: {other}"),
    }
}

/// 删掉 runtime-team 行：委派工具消失、runtime.team 为 None，但主循环照常。
#[tokio::test]
async fn removing_the_team_row_removes_delegation_tools() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = without_row(standard_merged(dir.path()), TEAM_PLUGIN_ID);
    let mut config = base_config(dir.path());
    config.subagents = true;
    let runtime = Runtime::assemble_with(&config, &[bundle])
        .await
        .expect("without runtime-team still assembles");

    assert!(runtime.service::<TeamService>().is_none());
    let registry = tools(&runtime);
    let names = registry.names();
    for tool in ["subagent", "team", "spawn_agent", "list_agents"] {
        assert!(!names.contains(&tool), "{tool} must be gone");
    }
    assert!(names.contains(&"read_file"));
}

/// 删掉 runtime-mcp 行：没有 McpService（也没有空实现兜底）、不读 mcp.toml，
/// 主循环与团队能力照常；MCP 的缺失作为可选依赖显式记进装配报告。
#[tokio::test]
async fn removing_the_mcp_row_removes_the_service_and_keeps_the_rest_running() {
    let dir = tempfile::tempdir().unwrap();
    // 如果 MCP 仍归 runtime-tools 所有，这份损坏的 mcp.toml 会让装配失败；
    // 删掉 MCP 行后装配必须根本不读它。
    std::fs::write(dir.path().join("mcp.toml"), "[[servers]]\nname = 1\n").unwrap();
    let bundle = without_row(standard_merged(dir.path()), MCP_PLUGIN_ID);
    let mut config = scripted_config(dir.path());
    config.subagents = true;
    let mut runtime = Runtime::assemble_with(&config, &[bundle])
        .await
        .expect("without runtime-mcp still assembles");

    assert!(
        runtime.mcp_host().is_none(),
        "no McpService when the row is gone"
    );
    assert!(
        runtime.mcp_host().is_none(),
        "there must be no empty McpService standing in for MCP"
    );
    assert!(
        runtime.service::<TeamService>().is_some(),
        "team is independent of MCP"
    );
    assert!(tools(&runtime).names().contains(&"read_file"));
    let report = runtime.build_report();
    assert!(
        !report.applied.contains(&MCP_PLUGIN_ID),
        "the MCP row did not apply: {:?}",
        report.applied
    );
    let agent_missing = report
        .missing_optional
        .iter()
        .find(|entry| entry.id == AGENT_PLUGIN_ID)
        .expect("the agent reports its missing optional capabilities");
    assert!(
        agent_missing.missing.contains(&MCP_SERVICE.name()),
        "the missing MCP row must be reported explicitly: {}",
        agent_missing.missing.join(", ")
    );

    let mut writer = runtime.take_session_writer().expect("session writer");
    let result = agent(&runtime)
        .run(&mut writer, "hello")
        .await
        .expect("a turn must still run without MCP");
    assert!(matches!(result.status, RunStatus::Completed));
    assert_eq!(result.final_text, "ok");
}

/// standard.toml 里的 runtime-mcp 是非 critical 行：工厂缺失只跳过该行，
/// 不会让整份预设装配失败，也不会留下假的 MCP 服务。
#[tokio::test]
async fn the_mcp_row_is_non_critical_when_its_factory_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let mut bundle = standard_merged(dir.path());
    let row = bundle
        .plugins
        .iter_mut()
        .find(|row| row.id == MCP_PLUGIN_ID)
        .expect("standard preset has a runtime-mcp row");
    assert!(!row.critical, "MCP must stay an optional capability row");
    row.plugin = "missing-mcp-factory".to_string();

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &[bundle])
        .await
        .expect("a non-critical MCP row with an unknown factory is skipped");
    assert!(runtime.mcp_host().is_none());
    assert!(!runtime.build_report().applied.contains(&MCP_PLUGIN_ID));
    assert!(tools(&runtime).names().contains(&"read_file"));
}

/// MCP 的连接开关随所有权移到 runtime-mcp 行：行配置 `mcp = false` 时不连接。
#[tokio::test]
async fn the_mcp_row_can_disable_mcp() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("mcp.toml"),
        "startup = \"warn\"\n[[servers]]\nname = \"broken\"\ncommand = \"drust-no-such-binary-8f3a\"\n",
    )
    .unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-mcp"
plugin = "runtime-mcp"
kind = "runtime"

[plugins.config]
mcp = false
"#,
        )
        .expect("mcp override layer parses"),
    );

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect("MCP can be disabled by its row");
    let mcp = runtime
        .mcp_host()
        .expect("the row still installs the McpService");
    assert_eq!(
        mcp.0.server_count(),
        0,
        "mcp = false must not connect any server"
    );
    assert!(mcp.0.status().is_empty());
}

/// MCP 工具必须在 runtime-team、runtime-ptc 与 runtime-agent 取工具快照之前进入共享宿主。
#[tokio::test]
async fn the_mcp_row_applies_before_team_ptc_and_agent() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.subagents = true;
    let runtime = Runtime::build(&config).await.expect("standard runtime");
    let applied = &runtime.build_report().applied;
    let position = |id: &str| {
        applied
            .iter()
            .position(|name| *name == id)
            .unwrap_or_else(|| panic!("{id} was not applied: {applied:?}"))
    };
    assert!(
        position(MCP_PLUGIN_ID) < position(TEAM_PLUGIN_ID),
        "MCP tools must enter the tool host before the team snapshot: {applied:?}"
    );
    assert!(
        position(MCP_PLUGIN_ID) < position(PTC_PLUGIN_ID),
        "MCP tools must enter the tool host before the PTC executor snapshot: {applied:?}"
    );
    assert!(
        position(MCP_PLUGIN_ID) < position(AGENT_PLUGIN_ID),
        "MCP tools must enter the tool host before the agent snapshot: {applied:?}"
    );
    assert!(
        position(PTC_PLUGIN_ID) < position(AGENT_PLUGIN_ID),
        "the agent picks the PTC executor after it was built: {applied:?}"
    );
    assert!(
        position(TEAM_PLUGIN_ID) < position(AGENT_PLUGIN_ID),
        "the agent snapshots tools after the team registers delegation tools: {applied:?}"
    );
}

/// 两个独立 runtime 各自拥有团队服务，不共享缓存。
#[tokio::test]
async fn two_runtimes_do_not_share_the_team_cache() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let mut config_a = base_config(dir_a.path());
    config_a.subagents = true;
    config_a.async_agents = true;
    let mut config_b = base_config(dir_b.path());
    config_b.subagents = true;
    config_b.async_agents = true;

    let runtime_a = Runtime::build(&config_a).await.expect("runtime a");
    let runtime_b = Runtime::build(&config_b).await.expect("runtime b");
    let team_a = runtime_a.service::<TeamService>().expect("team service a");
    let team_b = runtime_b.service::<TeamService>().expect("team service b");
    assert!(
        !Arc::ptr_eq(&team_a.host(), &team_b.host()),
        "each runtime owns its own subagent host"
    );
    let cache_a = team_a.runtime().expect("async team runtime a");
    let cache_b = team_b.runtime().expect("async team runtime b");
    assert!(
        !Arc::ptr_eq(&cache_a, &cache_b),
        "each runtime owns its own team cache"
    );
}

/// runtime-goal 服务：模型设定 goal 后按 goal_rounds 自动续跑，每轮都是真实 turn。
#[tokio::test]
async fn the_goal_service_continues_an_active_goal() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Capture::new(vec![
        tool_call_reply("goal", r#"{"action":"set","objective":"ship it"}"#),
        reply("round one"),
        reply("round two"),
    ]));
    let mut config = RuntimeConfig::new(dir.path()).with_provider(provider.clone());
    config.goal_rounds = 2;

    let mut runtime = Runtime::build(&config).await.unwrap();
    let goal = runtime
        .service::<GoalService>()
        .expect("runtime-goal row provides the service");
    assert_eq!(goal.max_rounds(), 2);
    let mut writer = runtime.take_session_writer().unwrap();
    let agent = agent(&runtime);

    let first = agent.run(&mut writer, "start").await.expect("first turn");
    assert_eq!(first.status, RunStatus::Completed);
    let result = goal
        .drive(agent.as_ref(), &mut writer, None, first)
        .await
        .expect("goal drive");
    assert_eq!(result.final_text, "round two");

    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), writer.session_id())
        .expect("session readable");
    assert_eq!(
        loaded
            .events
            .iter()
            .filter(|event| event.kind.name() == "run.started")
            .count(),
        2,
        "each continuation round is a real run"
    );
    assert_eq!(
        loaded
            .events
            .iter()
            .filter(|event| event.kind.name() == "user.message")
            .count(),
        2,
        "each continuation adds a synthetic user message"
    );
    let text = serde_json::to_string(&loaded.events).expect("events serialize");
    assert!(text.contains("自动继续 2/2"), "{text}");
}

/// 删掉 runtime-goal 行：不自动续跑，但 runtime 与当前轮照常。
#[tokio::test]
async fn removing_the_goal_row_degrades_to_single_turn() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(Capture::new(vec![reply("ok")]));
    let mut config = RuntimeConfig::new(dir.path()).with_provider(provider);
    config.goal_rounds = 4;
    let bundle = without_row(standard_merged(dir.path()), GOAL_PLUGIN_ID);

    let mut runtime = Runtime::assemble_with(&config, &[bundle])
        .await
        .expect("without runtime-goal still assembles");
    assert!(runtime.service::<GoalService>().is_none());
    let mut writer = runtime.take_session_writer().unwrap();
    let result = agent(&runtime)
        .run(&mut writer, "hello")
        .await
        .expect("turn runs");
    assert_eq!(result.final_text, "ok");
}

/// 上下文策略合并为 runtime-policy 后，行配置开关单独停用能力：按约定降级为
/// 关闭/无人可问，其余照常运行。
#[tokio::test]
async fn disabling_policy_flags_degrades_explicitly() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.asker = Some(Arc::new(NoUser));
    config.compaction = Some(CompactionPolicy::default());
    config.auto_title = Some(TitlePolicy::default());

    let full = Runtime::build(&config).await.expect("all rows assemble");
    assert!(full
        .service::<AskerService>()
        .and_then(|service| service.asker.clone())
        .is_some());
    assert!(full
        .service::<CompactionService>()
        .and_then(|service| service.policy)
        .is_some());
    assert!(full
        .service::<AutoTitleService>()
        .and_then(|service| service.policy)
        .is_some());
    drop(full);

    let layers = |field: &str| {
        let mut layers = standard_layers(dir.path());
        layers.push(
            Bundle::parse(&format!(
                r#"
[[plugins]]
id = "runtime-policy"
plugin = "runtime-policy"
kind = "runtime"

[plugins.config]
{field} = false
"#
            ))
            .expect("policy flag patch parses"),
        );
        layers
    };

    let without_asker = Runtime::assemble_with(&config, &layers("asker"))
        .await
        .expect("asker=false degrades");
    assert!(
        without_asker
            .service::<AskerService>()
            .and_then(|service| service.asker.clone())
            .is_none(),
        "no asker means nobody to ask"
    );

    let without_compaction = Runtime::assemble_with(&config, &layers("compaction"))
        .await
        .expect("compaction=false degrades");
    assert!(without_compaction
        .service::<CompactionService>()
        .and_then(|service| service.policy)
        .is_none());

    let without_title = Runtime::assemble_with(&config, &layers("auto_title"))
        .await
        .expect("auto_title=false degrades");
    assert!(without_title
        .service::<AutoTitleService>()
        .and_then(|service| service.policy)
        .is_none());
}

/// 删掉 agent 必需的策略行：kernel 明确报哪个插件缺哪个依赖，不能静默降级。
#[tokio::test]
async fn removing_a_required_policy_row_fails_with_a_missing_requirement() {
    let dir = tempfile::tempdir().unwrap();
    let merged = standard_merged(dir.path());
    for (missing_row, service) in [
        (APPROVAL_PLUGIN_ID, APPROVAL_SERVICE.name()),
        (SANDBOX_PLUGIN_ID, SANDBOX_SERVICE.name()),
        (POLICY_PLUGIN_ID, PRUNE_SERVICE.name()),
    ] {
        let bundle = without_row(merged.clone(), missing_row);
        let error = Runtime::assemble_with(&base_config(dir.path()), &[bundle])
            .await
            .expect_err("an agent without its required capability must fail");
        match error {
            RuntimeError::Kernel(KernelError::UnknownRequirement { plugin, missing }) => {
                // runtime-agent 与 runtime-team 都依赖这些关键策略行，先报哪一个都算明确。
                assert!(
                    plugin == AGENT_PLUGIN_ID || plugin == TEAM_PLUGIN_ID,
                    "unexpected requiring plugin: {plugin}"
                );
                assert_eq!(missing, service);
            }
            other => panic!("unexpected error for {missing_row}: {other}"),
        }
    }
}

/// sandbox 行配置可以显式选后端；非 Windows 上选 windows 后端必须报错，绝不静默放行。
#[tokio::test]
async fn the_sandbox_row_can_select_the_path_guard_backend() {
    use drust_sandbox::SandboxMode;

    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-sandbox"
plugin = "runtime-sandbox"
kind = "runtime"

[plugins.config]
backend = "path-guard"
"#,
        )
        .expect("sandbox override layer parses"),
    );
    let mut config = base_config(dir.path());
    config.sandbox = SandboxMode::WorkspaceWrite {
        root: dir.path().to_path_buf(),
    };

    let runtime = Runtime::assemble_with(&config, &layers)
        .await
        .expect("path guard backend assembles");
    let sandbox = runtime
        .service::<SandboxService>()
        .expect("SandboxService")
        .sandbox
        .clone()
        .expect("workspace-write installs a sandbox");
    assert_eq!(sandbox.name(), "path-guard");
}

#[cfg(not(windows))]
#[tokio::test]
async fn selecting_the_windows_backend_off_windows_is_an_explicit_error() {
    use drust_sandbox::SandboxMode;

    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-sandbox"
plugin = "runtime-sandbox"
kind = "runtime"

[plugins.config]
backend = "windows"
"#,
        )
        .expect("sandbox override layer parses"),
    );
    let mut config = base_config(dir.path());
    config.sandbox = SandboxMode::WorkspaceWrite {
        root: dir.path().to_path_buf(),
    };

    let error = Runtime::assemble_with(&config, &layers)
        .await
        .expect_err("windows backend is unavailable off windows");
    assert!(matches!(error, RuntimeError::Sandbox(_)), "{error}");
}
