//! provider/session 所有权回归：session 行自身选择后端/注入 store，打开会话的
//! 错误通过 Kernel Apply 还原为原始 RuntimeError，模型元信息由 provider 服务提供。

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use drust_kernel::Bundle;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_runtime::{
    HooksFactory, MemorySessionStore, ModelInfoService, Runtime, RuntimeConfig, RuntimeError,
    SessionService, SubagentHooksService,
};

/// 不需要网络的假 provider。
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
    let mut config = RuntimeConfig::new(dir).with_provider(Arc::new(FakeProvider));
    config.model = "test-model".to_string();
    config.workspace_diff = false;
    config
}

fn standard_layers(dir: &Path) -> Vec<Bundle> {
    drust_presets::layers(Some(dir), "standard").expect("built-in standard layers")
}

fn session_backend_layer(backend: &str) -> Bundle {
    Bundle::parse(&format!(
        r#"
[[plugins]]
id = "runtime-session"
plugin = "runtime-session"
kind = "runtime"

[plugins.config]
backend = "{backend}"
"#
    ))
    .expect("session backend layer parses")
}

#[tokio::test]
async fn the_session_row_can_select_the_memory_backend() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(session_backend_layer("memory"));

    let mut runtime = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect("memory-backed session row assembles");
    let writer = runtime.take_session_writer().expect("session writer");
    let session_id = writer.session_id().clone();
    drop(writer);
    assert!(
        matches!(
            runtime.take_session_writer(),
            Err(RuntimeError::MissingSessionWriter)
        ),
        "the writer is single-use"
    );

    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), &session_id)
        .expect("memory session is readable through SessionService");
    assert_eq!(
        loaded
            .events
            .iter()
            .filter_map(|event| (event.kind.name() == "model.selected").then_some(()))
            .count(),
        1
    );
    assert!(
        !dir.path().join("sessions").exists(),
        "the memory backend must not create the on-disk session directory"
    );
}

/// 不观察任何事件的最小 hooks 实现。
struct NoopHooks;

impl drust_agent::RunHooks for NoopHooks {}

#[tokio::test]
async fn host_subagent_hooks_are_used_by_the_telemetry_service() {
    let dir = tempfile::tempdir().unwrap();
    let called = Arc::new(AtomicUsize::new(0));
    let counter = called.clone();
    let host_hooks: HooksFactory = Arc::new(move |_child| {
        counter.fetch_add(1, Ordering::SeqCst);
        Arc::new(NoopHooks)
    });
    let mut config = base_config(dir.path());
    config.subagent_hooks = Some(host_hooks);

    let runtime = Runtime::assemble_with(&config, &standard_layers(dir.path()))
        .await
        .expect("runtime with host hooks assembles");
    let service = runtime
        .service::<SubagentHooksService>()
        .expect("runtime-telemetry provides the subagent hooks service");
    let _ = service.hooks()(&drust_core::SessionId::new());
    assert_eq!(called.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_injected_session_store_wins_over_the_row_backend() {
    let dir = tempfile::tempdir().unwrap();
    let config = base_config(dir.path());
    let memory = Arc::new(MemorySessionStore::from_config(
        &config,
        "fake",
        &config.model,
    ));
    let config = config.with_session_store(memory.clone());
    let mut layers = standard_layers(dir.path());
    layers.push(session_backend_layer("fs"));

    let mut runtime = Runtime::assemble_with(&config, &layers)
        .await
        .expect("injected store runtime assembles");
    let writer = runtime.take_session_writer().expect("session writer");
    let session_id = writer.session_id().clone();
    drop(writer);

    let loaded = memory.load(session_id.as_str()).expect("memory session");
    assert_eq!(loaded.header.id, session_id);
    assert!(
        loaded
            .events
            .iter()
            .any(|event| event.kind.name() == "model.selected"),
        "the injected store receives the model.selected event"
    );
    assert!(
        !dir.path().join("sessions").exists(),
        "the injected store wins even when the row asks for the fs backend"
    );
}

#[tokio::test]
async fn provider_model_info_is_a_typed_service_and_matches_session_events() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime =
        Runtime::assemble_with(&base_config(dir.path()), &standard_layers(dir.path()))
            .await
            .expect("standard runtime assembles");
    let info = runtime
        .service::<ModelInfoService>()
        .expect("runtime-provider provides ModelInfoService");
    assert_eq!(info.provider_label, "fake");
    assert_eq!(info.model, "test-model");

    let writer = runtime.take_session_writer().expect("session writer");
    let session_id = writer.session_id().clone();
    drop(writer);
    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), &session_id)
        .expect("session readable");
    let selected = loaded
        .events
        .iter()
        .find(|event| event.kind.name() == "model.selected")
        .expect("model.selected is recorded");
    let text = serde_json::to_string(&selected.kind).unwrap();
    assert!(text.contains("fake"), "{text}");
    assert!(text.contains("test-model"), "{text}");
}

#[tokio::test]
async fn unknown_and_invalid_resume_ids_keep_their_runtime_error_variants() {
    let dir = tempfile::tempdir().unwrap();
    let missing = drust_core::SessionId::new().to_string();
    let error = Runtime::assemble_with(
        &base_config(dir.path()).with_session_id(missing.clone()),
        &standard_layers(dir.path()),
    )
    .await
    .expect_err("unknown session id must fail the build");
    match error {
        RuntimeError::UnknownSession(reported) => assert_eq!(reported, missing),
        other => panic!("expected UnknownSession, got {other:?}"),
    }

    let error = Runtime::assemble_with(
        &base_config(dir.path()).with_session_id("not-a-valid-session"),
        &standard_layers(dir.path()),
    )
    .await
    .expect_err("malformed session id must fail the build");
    assert!(
        matches!(error, RuntimeError::InvalidSessionId(_)),
        "unexpected error: {error:?}"
    );
}

#[tokio::test]
async fn an_unknown_session_backend_is_rejected_as_a_row_config_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(session_backend_layer("sqlite"));
    let error = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect_err("unknown session backend must be rejected");
    match error {
        RuntimeError::Config { plugin, .. } => assert_eq!(plugin, "runtime-session"),
        other => panic!("expected Config error, got {other:?}"),
    }
}
