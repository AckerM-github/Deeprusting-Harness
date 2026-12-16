//! provider 插件化的契约测试：候选注册、预设行选 kind、注入覆盖与错误信息。
//!
//! 这些测试证明新增 provider 只需实现工厂并注册进候选表：runtime 不认识具体
//! 厂商，也没有按 kind 的分支；预设行、`provider_spec` 与注入实例三条路径都在。

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use drust_kernel::Bundle;
use drust_llm::{
    LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ProviderFactory, ProviderRegistry,
    ProviderSpec, Usage,
};
use drust_runtime::{
    AgentService, LlmService, Runtime, RuntimeConfig, RuntimeError, SessionService,
    PROVIDER_PLUGIN_ID,
};
use drust_session::{EventKind, FinishReason};

/// 不发网络请求的测试 provider：按构造时的名字上报，并回一句固定文本。
struct ScriptedProvider {
    name: &'static str,
}

impl ScriptedProvider {
    fn new(name: &'static str) -> Self {
        Self { name }
    }
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    fn name(&self) -> &str {
        self.name
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        let reply = ModelReply {
            text: "test-reply".to_string(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish_reason: FinishReason::Stop,
            usage: Some(Usage {
                input_tokens: 2,
                output_tokens: 1,
            }),
        };
        let _ = tx.send(LlmEvent::TextDelta(reply.text.clone())).await;
        Ok(reply)
    }
}

/// 测试内新 provider 的候选工厂：只实现接口，不需要 runtime/headless 改动。
struct TestFactory;

impl ProviderFactory for TestFactory {
    fn kind(&self) -> &'static str {
        "test-kind"
    }

    fn display_name(&self) -> &'static str {
        "Test Provider"
    }

    fn description(&self) -> &'static str {
        "test-only provider"
    }

    fn default_base_url(&self) -> Option<&'static str> {
        Some("https://test.default/v1")
    }

    fn build(&self, _spec: &ProviderSpec) -> Result<Arc<dyn LlmProvider>, LlmError> {
        Ok(Arc::new(ScriptedProvider::new("test-kind")))
    }
}

fn candidate_registry() -> ProviderRegistry {
    ProviderRegistry::new().with(Arc::new(TestFactory))
}

/// 内置 standard 能力层（不含任何用户层）。
fn standard_layers(dir: &Path) -> Vec<Bundle> {
    drust_presets::layers(Some(dir), "standard").expect("built-in standard layers")
}

/// 只改 runtime-provider 行：让预设行选中测试候选，并带上敏感字段验证不落盘。
fn provider_patch() -> Bundle {
    Bundle::parse(
        r#"
[[plugins]]
id = "runtime-provider"
plugin = "runtime-provider"
kind = "runtime"

[plugins.config]
kind = "test-kind"
model = "test-model"
base_url = "https://hidden.example/v1"
api_key = "row-secret-key"
"#,
    )
    .expect("provider row patch parses")
}

fn model_selected(
    runtime: &Runtime,
    dir: &Path,
    session_id: &drust_core::SessionId,
) -> (String, String) {
    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir, session_id)
        .expect("session readable");
    loaded
        .events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ModelSelected(data) => Some((data.provider.clone(), data.model.clone())),
            _ => None,
        })
        .expect("model.selected is recorded")
}

// 测试内新 provider 只注册进候选表，预设行就能选中它；schema 也跟着候选元数据走。
#[tokio::test]
async fn a_test_provider_in_the_candidates_is_selected_by_the_preset_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(provider_patch());
    let config = RuntimeConfig::new(dir.path()).with_provider_registry(candidate_registry());

    let mut runtime = Runtime::assemble_with(&config, &layers)
        .await
        .expect("a candidate provider assembles without runtime changes");
    assert_eq!(
        runtime
            .service::<LlmService>()
            .expect("LlmService")
            .0
            .name(),
        "test-kind"
    );

    // 候选工厂声明的 schema 通过 runtime-provider 行暴露给宿主。
    let schemas = runtime.plugin_schemas();
    let (_, schema) = schemas
        .iter()
        .find(|(id, _)| *id == PROVIDER_PLUGIN_ID)
        .expect("the provider row has a schema slot");
    let schema = schema
        .as_ref()
        .expect("the provider row carries the candidate schema");
    assert_eq!(schema["properties"]["kind"]["const"], "test-kind");
    assert_eq!(
        schema["properties"]["base_url"]["default"],
        "https://test.default/v1"
    );

    let mut writer = runtime.take_session_writer().unwrap();
    let session_id = writer.session_id().clone();
    let result = runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .run(&mut writer, "hello")
        .await
        .expect("turn runs through the candidate provider");
    assert_eq!(result.final_text, "test-reply");
    drop(writer);

    assert_eq!(
        model_selected(&runtime, dir.path(), &session_id),
        ("test-kind".to_string(), "test-model".to_string())
    );
    // B12：provider 行里的 base_url/api_key 绝不能跟着 model.selected 落盘。
    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), &session_id)
        .expect("session readable");
    for event in &loaded.events {
        let rendered = format!("{:?}", event.kind);
        assert!(
            !rendered.contains("hidden.example"),
            "base_url leaked into the log: {rendered}"
        );
        assert!(
            !rendered.contains("row-secret-key"),
            "api key leaked into the log: {rendered}"
        );
    }
}

// --provider 走的 provider_spec 路径同样只看候选表；注入新候选即可选到新 kind。
#[tokio::test]
async fn a_provider_spec_uses_the_injected_candidate_registry() {
    let dir = tempfile::tempdir().unwrap();
    let config = RuntimeConfig::new(dir.path())
        .with_provider_registry(candidate_registry())
        .with_provider_spec(ProviderSpec::new("test-kind", "spec-model"));

    let mut runtime = Runtime::assemble_with(&config, &standard_layers(dir.path()))
        .await
        .expect("a provider spec resolves through the injected candidates");
    assert_eq!(
        runtime
            .service::<LlmService>()
            .expect("LlmService")
            .0
            .name(),
        "test-kind"
    );
    let writer = runtime.take_session_writer().unwrap();
    let session_id = writer.session_id().clone();
    drop(writer);
    assert_eq!(
        model_selected(&runtime, dir.path(), &session_id),
        ("test-kind".to_string(), "spec-model".to_string())
    );
}

// 程序化 with_provider 注入优先：即使行里写了 kind 且候选表为空也照样装配。
#[tokio::test]
async fn an_injected_provider_instance_wins_over_the_row_config() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(provider_patch());
    // 候选表为空：一旦去解析行里的 kind 就会失败。
    let config = RuntimeConfig::new(dir.path())
        .with_provider_registry(ProviderRegistry::new())
        .with_provider(Arc::new(ScriptedProvider::new("injected")));

    let runtime = Runtime::assemble_with(&config, &layers)
        .await
        .expect("an injected provider must bypass the row");
    assert_eq!(
        runtime
            .service::<LlmService>()
            .expect("LlmService")
            .0
            .name(),
        "injected"
    );
    // 注入实例没有候选工厂，但 runtime-provider 行仍要有可编辑的通用行 schema；
    // 它来自共享目录，不冒充任何具体候选的 schema（因此没有 const kind）。
    let schemas = runtime.plugin_schemas();
    let (_, schema) = schemas
        .iter()
        .find(|(id, _)| *id == PROVIDER_PLUGIN_ID)
        .expect("the provider row has a schema slot");
    let schema = schema
        .as_ref()
        .expect("an injected instance still exposes the row schema");
    assert_eq!(schema["properties"]["kind"]["type"], "string");
    assert!(
        schema["properties"]["kind"].get("const").is_none(),
        "the fallback row schema must not pretend to be one candidate"
    );
}

// 未知 kind 的错误必须点名坏 kind 与「注入后」的已知候选，不回退到内置三家。
#[tokio::test]
async fn an_unknown_kind_lists_the_injected_candidates_not_the_builtins() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-provider"
plugin = "runtime-provider"
kind = "runtime"

[plugins.config]
kind = "mystery"
model = "x"
api_key = "k"
"#,
        )
        .expect("unknown kind patch parses"),
    );
    let config = RuntimeConfig::new(dir.path()).with_provider_registry(candidate_registry());

    let error = Runtime::assemble_with(&config, &layers)
        .await
        .expect_err("an unknown kind must fail");
    let rendered = error.to_string();
    assert!(rendered.contains("mystery"), "{rendered}");
    assert!(rendered.contains("known kinds"), "{rendered}");
    assert!(rendered.contains("test-kind"), "{rendered}");
    assert!(
        !rendered.contains("deepseek"),
        "injected candidates replace the builtins: {rendered}"
    );
    assert!(
        !dir.path().join("sessions").exists(),
        "provider resolution fails before any session file is created"
    );
}

// 删掉 runtime-provider 行时错误要直接指出缺 LlmService 与对应行，而不是 kernel 的泛化报错。
#[tokio::test]
async fn removing_the_provider_row_reports_the_missing_llm_service() {
    let dir = tempfile::tempdir().unwrap();
    let merged = Bundle::merged(&standard_layers(dir.path())).expect("standard layers compose");
    let bundle = Bundle {
        plugins: merged
            .plugins
            .into_iter()
            .filter(|row| row.id != PROVIDER_PLUGIN_ID)
            .collect(),
    };
    let config =
        RuntimeConfig::new(dir.path()).with_provider(Arc::new(ScriptedProvider::new("injected")));

    let error = Runtime::assemble_with(&config, &[bundle])
        .await
        .expect_err("a runtime without a provider row must fail");
    match error {
        RuntimeError::MissingService { service, row } => {
            assert_eq!(service, "LlmService");
            assert_eq!(row, PROVIDER_PLUGIN_ID);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(
        !dir.path().join("sessions").exists(),
        "a missing provider row fails before opening a session"
    );
}

// 默认候选表仍然注册三家内置 provider，并带齐 metadata 与配置 schema。
#[test]
fn the_default_catalog_exposes_metadata_for_the_three_builtin_providers() {
    let registry = drust_runtime::default_provider_registry();
    assert_eq!(registry.kinds(), vec!["anthropic", "deepseek", "openai"]);
    for kind in ["anthropic", "deepseek", "openai"] {
        let metadata = registry
            .describe(kind)
            .expect("the builtin provider is registered");
        assert_eq!(metadata.kind, kind);
        assert!(!metadata.display_name.is_empty(), "{metadata:?}");
        assert!(!metadata.description.is_empty(), "{metadata:?}");
        assert!(metadata.default_base_url.is_some(), "{metadata:?}");
        assert_eq!(metadata.config_schema["type"], "object");
        assert_eq!(metadata.config_schema["properties"]["kind"]["const"], kind);
    }
}

// 从候选工厂构建的 provider 用注册表 kind 落 model.selected（B12），即使 wire 名不同。
#[tokio::test]
async fn model_selected_records_the_registered_kind_not_the_wire_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-provider"
plugin = "runtime-provider"
kind = "runtime"

[plugins.config]
kind = "openai"
model = "gpt-4o-mini"
base_url = "http://127.0.0.1:1/v1"
api_key = "test-key"
"#,
        )
        .expect("openai row patch parses"),
    );
    let config = RuntimeConfig::new(dir.path());

    let mut runtime = Runtime::assemble_with(&config, &layers)
        .await
        .expect("the default catalog resolves the openai kind");
    assert_eq!(
        runtime
            .service::<LlmService>()
            .expect("LlmService")
            .0
            .name(),
        "openai-compatible",
        "the wire provider keeps its own name"
    );
    let writer = runtime.take_session_writer().unwrap();
    let session_id = writer.session_id().clone();
    drop(writer);
    assert_eq!(
        model_selected(&runtime, dir.path(), &session_id),
        ("openai".to_string(), "gpt-4o-mini".to_string())
    );
}
