//! PTC 运行时契约：默认关闭、后端替换、行级配置与缺行降级。
//!
//! 这些测试证明 PTC 不再是 `AgentPlugin` 里的硬编码分支：执行器由 `runtime-ptc`
//! 行装配成 `PtcService`，CodeRunner 后端按名字从注册表选择，缺行时明确降级为
//! 普通工具执行。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use drust_core::Role;
use drust_kernel::Bundle;
use drust_kernel::FailureStage;
use drust_llm::{
    LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall, ToolSpec, Usage,
};
use drust_ptc::{CodeResult, CodeRunner, CodeRunnerFactory, CodeRunnerRegistry, ToolBridge};
use drust_runtime::services::PTC_SERVICE;
use drust_runtime::{
    AgentService, ApprovalMode, PtcService, Runtime, RuntimeConfig, ToolsService, PTC_PLUGIN_ID,
};
use drust_session::FinishReason;

/// 记录请求并按脚本回答的 provider；只用于检查模型可见的工具与工具结果。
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

fn tool_call_reply(name: &str, arguments: &str) -> ModelReply {
    ModelReply {
        text: String::new(),
        reasoning: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_ptc".to_string(),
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

fn tool_names(request: &ModelRequest) -> Vec<String> {
    request
        .tools
        .iter()
        .map(|tool: &ToolSpec| tool.name.clone())
        .collect()
}

/// 记录收到的源码并返回固定输出的假 runner。
struct RecordingRunner {
    output: String,
    seen: Mutex<Vec<String>>,
}

impl RecordingRunner {
    fn new(output: impl Into<String>) -> Self {
        Self {
            output: output.into(),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("seen lock").clone()
    }
}

#[async_trait]
impl CodeRunner for RecordingRunner {
    async fn run(&self, code: &str, _bridge: Arc<dyn ToolBridge>) -> drust_ptc::Result<CodeResult> {
        self.seen.lock().expect("seen lock").push(code.to_string());
        Ok(CodeResult {
            output: self.output.clone(),
            error: None,
            tool_calls: 0,
        })
    }
}

/// 测试后端：记录构造次数，返回共用同一个 RecordingRunner 的 runner。
struct RecordingBackend {
    kind: &'static str,
    runner: Arc<RecordingRunner>,
    built: AtomicUsize,
}

impl RecordingBackend {
    fn new(kind: &'static str, output: &str) -> Self {
        Self {
            kind,
            runner: Arc::new(RecordingRunner::new(output)),
            built: AtomicUsize::new(0),
        }
    }

    fn built(&self) -> usize {
        self.built.load(Ordering::SeqCst)
    }

    fn seen(&self) -> Vec<String> {
        self.runner.seen()
    }
}

impl CodeRunnerFactory for RecordingBackend {
    fn kind(&self) -> &str {
        self.kind
    }

    fn build(&self) -> Arc<dyn CodeRunner> {
        self.built.fetch_add(1, Ordering::SeqCst);
        self.runner.clone()
    }
}

fn standard_layers(dir: &Path) -> Vec<Bundle> {
    drust_presets::layers(Some(dir), "standard").expect("built-in standard layers")
}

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

fn config(dir: &Path, provider: Arc<dyn LlmProvider>) -> RuntimeConfig {
    RuntimeConfig::new(dir).with_provider(provider)
}

// 默认配置（standard 行 enabled = false，宿主未开 --ptc）：PtcService 存在但关闭，
// 不构造任何 runner；模型看到的是普通工具表，不含 run_code。
#[tokio::test]
async fn ptc_is_off_by_default_and_never_builds_a_runner() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(RecordingBackend::new("fake", "never"));
    let provider = Arc::new(Capture::new(vec![reply("ok")]));
    let mut config = config(dir.path(), provider.clone());
    config.ptc_runners = Some(CodeRunnerRegistry::new().with(backend.clone()));

    let mut runtime = Runtime::build(&config)
        .await
        .expect("standard assembles without node");

    let service = runtime
        .service::<PtcService>()
        .expect("runtime-ptc row provides a service");
    assert!(!service.enabled(), "PTC must be off by default");
    assert!(service.executor.is_none());
    assert!(service.tools.is_empty(), "no run_code tool when off");
    assert_eq!(
        backend.built(),
        0,
        "no runner is constructed when PTC is off"
    );
    let tools = runtime
        .service::<ToolsService>()
        .expect("ToolsService")
        .registry();
    assert!(tools.get("read_file").is_some());
    assert!(tools.get("run_code").is_none());

    let mut writer = runtime.take_session_writer().unwrap();
    runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .run(&mut writer, "hello")
        .await
        .expect("turn runs with normal tools");
    let requests = provider.requests();
    let names = tool_names(&requests[0]);
    assert!(names.contains(&"read_file".to_string()), "{names:?}");
    assert!(!names.contains(&"run_code".to_string()), "{names:?}");
}

// 替换 Runner 后端：通过 backend 名 + 注入注册表选择 fake 后端，run_code 的产出
// 来自该后端而不是 node；模型仍只看到 run_code。
#[tokio::test]
async fn replacing_the_runner_backend_drives_run_code() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(RecordingBackend::new("fake", "fake-output"));
    let provider = Arc::new(Capture::new(vec![
        tool_call_reply("run_code", r#"{"code":"return 1;"}"#),
        reply("done"),
    ]));
    let mut config = config(dir.path(), provider.clone());
    config.ptc = true;
    config.ptc_backend = Some("fake".to_string());
    config.ptc_runners = Some(CodeRunnerRegistry::new().with(backend.clone()));

    let mut runtime = Runtime::build(&config).await.expect("ptc assembles");
    assert!(runtime
        .service::<PtcService>()
        .is_some_and(|service| service.enabled()));
    assert_eq!(
        backend.built(),
        1,
        "the selected backend is constructed once"
    );

    let mut writer = runtime.take_session_writer().unwrap();
    runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .run(&mut writer, "hello")
        .await
        .expect("turn runs");

    assert_eq!(backend.seen(), vec!["return 1;".to_string()]);
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        tool_names(&requests[0]),
        vec!["run_code".to_string()],
        "PTC hides every other tool"
    );
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|message| message.text().contains("fake-output")),
        "the model must see the replaced backend's output"
    );
}

// 行级 enabled 独立于宿主开关：宿主没开 --ptc，行配置 enabled = true 也能启用。
#[tokio::test]
async fn the_ptc_row_can_enable_ptc_without_the_host_flag() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(RecordingBackend::new("fake", "from-row"));
    let provider = Arc::new(Capture::new(vec![reply("ok")]));
    let mut config = config(dir.path(), provider);
    config.ptc_runners = Some(CodeRunnerRegistry::new().with(backend.clone()));
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-ptc"
plugin = "runtime-ptc"
kind = "runtime"

[plugins.config]
enabled = true
backend = "fake"
"#,
        )
        .expect("ptc override layer parses"),
    );

    let runtime = Runtime::assemble_with(&config, &layers)
        .await
        .expect("row-enabled ptc assembles");

    let service = runtime.service::<PtcService>().expect("ptc service");
    assert!(service.enabled(), "the row flag enables PTC on its own");
    assert_eq!(service.tools.names(), vec!["run_code"]);
    assert_eq!(backend.built(), 1);
    assert!(runtime
        .service::<ToolsService>()
        .expect("ToolsService")
        .registry()
        .get("run_code")
        .is_none());
}

// PTC 执行器的内部工具快照取在工具收口之后：包含工具行与 runtime-team 注册的
// 委派工具，所以程序里也能调用 subagent / team（仍受允许集与逐次审批约束）。
#[tokio::test]
async fn ptc_executor_sees_tools_registered_after_tool_rows() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(RecordingBackend::new("fake", "never"));
    let mut config = config(dir.path(), Arc::new(Capture::new(vec![reply("ok")])));
    config.ptc = true;
    config.subagents = true;
    config.ptc_backend = Some("fake".to_string());
    config.ptc_runners = Some(CodeRunnerRegistry::new().with(backend));

    let runtime = Runtime::build(&config).await.expect("ptc + team assembles");
    let executor = runtime
        .service::<PtcService>()
        .and_then(|service| service.executor.clone())
        .expect("ptc executor");
    let allowed = executor.allowed_tools();
    for expected in ["read_file", "subagent", "team"] {
        assert!(
            allowed.contains(&expected),
            "the snapshot misses {expected}: {allowed:?}"
        );
    }
}

// 未知后端在启用时是 runtime-ptc（critical=false）的工厂失败：记录进
// BuildReport 并继续装配，绝不静默回退到 node。
#[tokio::test]
async fn an_unknown_runner_backend_is_reported_as_a_factory_failure() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path(), Arc::new(Capture::new(vec![reply("ok")])));
    config.ptc = true;
    config.ptc_backend = Some("missing-backend".to_string());

    let runtime = Runtime::build(&config)
        .await
        .expect("a non-critical PTC factory failure must not abort the whole runtime");
    let report = runtime.build_report();
    let failure = report
        .failed
        .iter()
        .find(|failure| failure.id == PTC_PLUGIN_ID)
        .expect("runtime-ptc is reported as failed");
    assert_eq!(failure.stage, FailureStage::Factory);
    assert!(
        failure.error.contains("missing-backend"),
        "{}",
        failure.error
    );
    assert!(failure.error.contains("node"), "{}", failure.error);
    assert!(
        runtime.service::<PtcService>().is_none(),
        "a failed PTC factory must not leave a PtcService behind"
    );
}

// 缺行降级：删掉 runtime-ptc 行后即使宿主请求 PTC，也明确回到普通工具执行，
// 构建报告里能看出 runtime-agent 缺了可选依赖。
#[tokio::test]
async fn removing_the_ptc_row_degrades_to_normal_tools() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(RecordingBackend::new("fake", "never"));
    let provider = Arc::new(Capture::new(vec![reply("ok")]));
    let mut config = config(dir.path(), provider.clone());
    config.ptc = true;
    config.ptc_runners = Some(CodeRunnerRegistry::new().with(backend.clone()));
    let bundle = without_row(standard_merged(dir.path()), PTC_PLUGIN_ID);

    let mut runtime = Runtime::assemble_with(&config, &[bundle])
        .await
        .expect("a runtime without the ptc row still assembles");

    assert!(
        runtime.service::<PtcService>().is_none(),
        "no row means no PtcService"
    );
    assert_eq!(backend.built(), 0, "no runner is built for a missing row");
    let report = runtime.build_report();
    let agent = report
        .missing_optional
        .iter()
        .find(|entry| entry.id == "runtime-agent")
        .expect("runtime-agent reports the missing optional dependency");
    assert!(
        agent.missing.contains(&PTC_SERVICE.name()),
        "missing list: {:?}",
        agent.missing
    );

    let mut writer = runtime.take_session_writer().unwrap();
    runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .run(&mut writer, "hello")
        .await
        .expect("turn runs with normal tools");
    let names = tool_names(&provider.requests()[0]);
    assert!(names.contains(&"read_file".to_string()), "{names:?}");
    assert!(!names.contains(&"run_code".to_string()), "{names:?}");
}

// 行 schema 与行配置一致：未知字段在装配期被拒，runtime-ptc 的 schema 可被插件页读到。
#[tokio::test]
async fn the_ptc_row_schema_rejects_unknown_fields() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path(), Arc::new(Capture::new(vec![reply("ok")])));
    let runtime = Runtime::build(&config).await.expect("standard assembles");
    let schemas = runtime.plugin_schemas();
    let (_, schema) = schemas
        .iter()
        .find(|(id, _)| *id == PTC_PLUGIN_ID)
        .expect("runtime-ptc exposes a schema");
    let schema = schema.as_ref().expect("schema is not empty");
    assert_eq!(schema["additionalProperties"], serde_json::json!(false));
    assert!(schema["properties"]["enabled"].is_object());
    assert!(schema["properties"]["backend"].is_object());
    let (_, tool_schema) = schemas
        .iter()
        .find(|(id, _)| *id == "tool-run-code")
        .expect("the tool-run-code row is visible to the plugin page");
    assert!(
        tool_schema.is_some(),
        "the run_code tool row exposes its schema"
    );
    drop(runtime);

    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-ptc"
plugin = "runtime-ptc"
kind = "runtime"

[plugins.config]
enabled = false
mystery = true
"#,
        )
        .expect("bad layer parses"),
    );
    let runtime = Runtime::assemble_with(&config, &layers)
        .await
        .expect("a non-critical runtime-ptc factory failure must not abort the runtime");
    let report = runtime.build_report();
    let failure = report
        .failed
        .iter()
        .find(|failure| failure.id == PTC_PLUGIN_ID)
        .expect("runtime-ptc is reported as failed");
    assert_eq!(failure.stage, FailureStage::Factory);
    assert!(failure.error.contains("mystery"), "{}", failure.error);
    assert!(runtime.service::<PtcService>().is_none());
}

// B19：run_code 仍逐次需要审批；ApprovalPolicy::Deny 下后端一次都不执行。
#[tokio::test]
async fn run_code_still_requires_approval() {
    let dir = tempfile::tempdir().unwrap();
    let backend = Arc::new(RecordingBackend::new("fake", "must not run"));
    let provider = Arc::new(Capture::new(vec![
        tool_call_reply("run_code", r#"{"code":"return 1;"}"#),
        reply("done"),
    ]));
    let mut config = config(dir.path(), provider.clone());
    config.ptc = true;
    config.ptc_backend = Some("fake".to_string());
    config.ptc_runners = Some(CodeRunnerRegistry::new().with(backend.clone()));
    config.approval = ApprovalMode::Deny;

    let mut runtime = Runtime::build(&config).await.expect("ptc assembles");
    let mut writer = runtime.take_session_writer().unwrap();
    let result = runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .run(&mut writer, "hello")
        .await
        .expect("turn finishes after the denial");

    assert_eq!(
        result.tool_calls, 1,
        "the denied call is still accounted for"
    );
    assert_eq!(
        backend.built(),
        1,
        "the backend was constructed but not run"
    );
    assert!(
        backend.seen().is_empty(),
        "run_code must not execute before approval"
    );
    let requests = provider.requests();
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|message| message.role == Role::Tool && message.is_error),
        "the model must receive an error tool result"
    );
}
