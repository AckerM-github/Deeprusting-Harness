//! Agent 抽象的装配期替换契约：默认实现是 AgentLoop，注入另一个工厂即换实现。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use drust_agent::{Agent, AgentFactory, AgentSpec, BudgetUsage, RunResult};
use drust_core::RunId;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_runtime::{AgentService, Runtime, RuntimeConfig, SessionService};
use drust_session::{RunStatus, SessionWriter, TurnReason};

/// 不需要网络的假 provider：装配期只要求有 provider，循环不会被调用。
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

/// 第二实现：不读写会话事件，只返回一个标记结果，用来证明循环被替换。
struct StubAgent {
    cancel: Arc<AtomicBool>,
}

impl StubAgent {
    fn outcome(&self) -> RunResult {
        RunResult {
            run_id: RunId::new(),
            status: RunStatus::Completed,
            reason: TurnReason::Completed,
            final_text: "stub".to_string(),
            steps: 0,
            tool_calls: 0,
            usage: BudgetUsage::default(),
            last_message_id: None,
        }
    }
}

#[async_trait]
impl Agent for StubAgent {
    async fn run(
        &self,
        _writer: &mut SessionWriter,
        _prompt: &str,
    ) -> drust_agent::Result<RunResult> {
        Ok(self.outcome())
    }

    async fn resume(&self, _writer: &mut SessionWriter) -> drust_agent::Result<RunResult> {
        Ok(self.outcome())
    }

    fn cancel_handle(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// 编译期选定的第二实现工厂。
struct StubFactory;

impl AgentFactory for StubFactory {
    fn build(&self, _spec: AgentSpec) -> Arc<dyn Agent> {
        Arc::new(StubAgent {
            cancel: Arc::new(AtomicBool::new(false)),
        })
    }
}

/// 注册第二实现后，Runtime 的 agent 服务就是它，生产默认循环不会被调用。
#[tokio::test]
async fn a_registered_agent_implementation_replaces_the_loop() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = RuntimeConfig::new(dir.path()).with_provider(Arc::new(FakeProvider));
    config.agent_factory = Some(Arc::new(StubFactory));

    let mut runtime = Runtime::build(&config).await.unwrap();
    let mut writer = runtime.take_session_writer().unwrap();
    let session_id = writer.session_id().clone();

    let agent = runtime.service::<AgentService>().expect("AgentService");
    let result = agent.0.run(&mut writer, "hello").await.expect("stub run");
    assert_eq!(result.final_text, "stub");
    assert_eq!(result.steps, 0);

    agent.0.cancel();
    assert!(agent.0.cancel_handle().load(Ordering::SeqCst));

    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), &session_id)
        .unwrap();
    assert!(
        loaded
            .events
            .iter()
            .all(|event| event.kind.name() == "model.selected"),
        "the default loop must not have written any turn events"
    );
}
