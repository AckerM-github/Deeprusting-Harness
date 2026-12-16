//! HostServices / TurnContext 分层：长期句柄跨轮复用，轮级状态每轮重建。

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use drust_agent::{InterceptorRegistry, NoUser, RunHooks};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_runtime::drust_schedule::{Clock, ScheduleService};
use drust_runtime::{
    HooksFactory, Host, LlmService, McpRuntime, McpService, MemorySessionStore, ModelInfoService,
    Runtime, RuntimeConfig, SessionService,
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

struct NoopHooks;

impl RunHooks for NoopHooks {}

struct OtherProvider;

#[async_trait]
impl LlmProvider for OtherProvider {
    fn name(&self) -> &str {
        "other"
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        _tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        Err(LlmError::Protocol("other provider".to_string()))
    }
}

fn base_config(dir: &Path, provider: Arc<dyn LlmProvider>) -> RuntimeConfig {
    let mut config = RuntimeConfig::new(dir).with_provider(provider);
    config.model = "host-model".to_string();
    config
}

#[tokio::test]
async fn host_services_reuse_provider_session_store_and_injection_seams() {
    let dir = tempfile::tempdir().unwrap();
    let provider: Arc<dyn LlmProvider> = Arc::new(FakeProvider);
    let memory = {
        let seed = base_config(dir.path(), provider.clone());
        Arc::new(MemorySessionStore::from_config(&seed, "fake", "host-model"))
    };
    let registry = Arc::new(InterceptorRegistry::new());
    let clock: Clock = Arc::new(|| 1_700_000_000);
    let schedule = ScheduleService::with_clock(dir.path(), clock);
    let hooks: HooksFactory = Arc::new(|_| Arc::new(NoopHooks));

    let mut config = base_config(dir.path(), provider.clone());
    config.session_store = Some(memory.clone());
    config.interceptors = Some(registry.clone());
    config.schedule_service = Some(schedule);
    config.asker = Some(Arc::new(NoUser));
    config.subagent_hooks = Some(hooks);

    let (host, mut first) = Host::build(&config)
        .await
        .expect("first turn builds a host");
    let first_writer = first.take_session_writer().expect("first session writer");
    let first_session_id = first_writer.session_id().clone();
    drop(first_writer);

    // 下一轮配置故意带一个不同的 provider，证明 Host 的注入优先于普通配置字段。
    let mut next = RuntimeConfig::new(dir.path());
    next.model = "changed-model".to_string();
    next.provider = Some(Arc::new(OtherProvider));
    next.interceptors = None;
    next.session_store = None;
    next.schedule_service = None;
    next.asker = None;
    next.subagent_hooks = None;

    let mut second = host.turn(&next).await.expect("second turn builds");
    let llm = second.service::<LlmService>().expect("LlmService");
    assert!(
        Arc::ptr_eq(&llm.0, &provider),
        "the long-lived provider instance is reused"
    );
    let info = second
        .service::<ModelInfoService>()
        .expect("ModelInfoService");
    assert_eq!(info.provider_label, "fake");
    assert_eq!(info.model, "host-model", "host model metadata wins");

    // 新会话落在宿主持有的 memory store 上；旧会话也能从同一 store 读回。
    let second_writer = second.take_session_writer().expect("second session writer");
    let second_session_id = second_writer.session_id().clone();
    drop(second_writer);
    let session = second.service::<SessionService>().expect("SessionService");
    let first_loaded = session
        .read(dir.path(), &first_session_id)
        .expect("the first session lives in the host store");
    assert_eq!(first_loaded.header.id, first_session_id);
    let second_loaded = session
        .read(dir.path(), &second_session_id)
        .expect("the second session lives in the host store");
    assert!(second_loaded
        .events
        .iter()
        .any(|event| event.kind.name() == "model.selected"));
    assert!(
        !dir.path().join("sessions").exists(),
        "the host memory store must not fall back to the fs backend"
    );

    let mut probe = RuntimeConfig::new(dir.path());
    host.services().apply(&mut probe);
    assert!(probe
        .interceptors
        .as_ref()
        .is_some_and(|value| Arc::ptr_eq(value, &registry)));
    assert!(probe.asker.is_some());
    assert!(probe.schedule_service.is_some());
    assert!(probe.subagent_hooks.is_some());
    assert!(probe.session_store.is_some());
    assert!(probe
        .provider
        .as_ref()
        .is_some_and(|value| Arc::ptr_eq(value, &provider)));
    assert!(probe.model_info.is_some());
    assert_eq!(probe.model, "host-model");
}

#[tokio::test]
async fn runtime_host_services_accessor_matches_host_extraction() {
    let dir = tempfile::tempdir().unwrap();
    let provider: Arc<dyn LlmProvider> = Arc::new(FakeProvider);
    let config = base_config(dir.path(), provider);
    let runtime = drust_runtime::Runtime::build(&config)
        .await
        .expect("standard runtime builds");
    let host = drust_runtime::Host::from_runtime(&runtime);
    let mut config = RuntimeConfig::new(dir.path());
    host.services().apply(&mut config);
    assert!(config.provider.is_some());
    assert!(config.model_info.is_some());
    let mut from_runtime = RuntimeConfig::new(dir.path());
    runtime.host_services().apply(&mut from_runtime);
    assert!(from_runtime.provider.is_some());
    assert!(from_runtime.model_info.is_some());
}

#[tokio::test]
async fn an_injected_mcp_service_wins_over_reading_mcp_config() {
    let dir = tempfile::tempdir().unwrap();
    let provider: Arc<dyn LlmProvider> = Arc::new(FakeProvider);
    let mut off = base_config(dir.path(), provider.clone());
    off.mcp = false;
    let empty = McpService(Arc::new(
        McpRuntime::start(&off).await.expect("empty MCP runtime"),
    ));
    let mut config = base_config(dir.path(), provider);
    config.mcp = true;
    config.mcp_service = Some(empty.clone());

    let runtime = Runtime::build(&config).await.expect("runtime builds");
    let host = runtime.mcp_host().expect("injected McpService");
    assert!(
        Arc::ptr_eq(&host.0, &empty.0),
        "runtime-mcp reuses the host-owned MCP runtime"
    );
}
