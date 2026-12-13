//! Live progress tests: the parent follows a running child instead of waiting
//! for it to finish.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_agent::RunHooks;
use drust_core::{now_ms, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall, Usage};
use drust_session::{FinishReason, Origin, RunStatus, SessionHeader, SessionWriter};
use drust_team::{
    AgentProgress, HooksFactory, ParentInfo, ProgressReceiver, SubagentHost, SubagentSpec,
    TeamRuntime,
};
use drust_tools::{Registry, Result as ToolResult, Tool, ToolContext, ToolOutcome};

/// A provider that hands out pre-written replies in order, after a delay.
struct Scripted {
    replies: Mutex<VecDeque<ModelReply>>,
    delay: Duration,
}

impl Scripted {
    fn delayed(replies: Vec<ModelReply>, delay: Duration) -> Self {
        Self {
            replies: Mutex::new(VecDeque::from(replies)),
            delay,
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
    ) -> std::result::Result<ModelReply, LlmError> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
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

/// A provider that streams many text fragments at once, for the lag test.
struct Burst {
    delay: Duration,
    chunks: usize,
}

#[async_trait]
impl LlmProvider for Burst {
    fn name(&self) -> &str {
        "burst"
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> std::result::Result<ModelReply, LlmError> {
        tokio::time::sleep(self.delay).await;
        for index in 0..self.chunks {
            let _ = tx.send(LlmEvent::TextDelta(format!("chunk-{index}"))).await;
        }
        Ok(reply("burst done"))
    }
}

fn reply(text: &str) -> ModelReply {
    ModelReply {
        text: text.to_string(),
        reasoning: String::new(),
        tool_calls: Vec::new(),
        finish_reason: FinishReason::Stop,
        usage: Some(Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

fn tool_reply(name: &str, arguments: Value) -> ModelReply {
    ModelReply {
        text: String::new(),
        reasoning: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_0123456789abcdef".to_string(),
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

/// A tool that stays busy long enough for the parent to watch it run.
struct Sleepy;

#[async_trait]
impl Tool for Sleepy {
    fn name(&self) -> &str {
        "sleepy"
    }

    fn description(&self) -> &str {
        "sleep before answering"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> ToolResult<ToolOutcome> {
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok(ToolOutcome::ok("slept"))
    }
}

/// RunHooks sink a factory builds per child, recording the session it saw.
struct RecordingHooks {
    session: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl RunHooks for RecordingHooks {
    fn run_finished(&self, _status: RunStatus, _text: &str) {
        self.log
            .lock()
            .expect("hooks log")
            .push(format!("finished:{}", self.session));
    }
}

fn recording_factory(
    calls: Arc<Mutex<Vec<SessionId>>>,
    log: Arc<Mutex<Vec<String>>>,
) -> HooksFactory {
    Arc::new(move |session: &SessionId| -> Arc<dyn RunHooks> {
        calls
            .lock()
            .expect("factory call log")
            .push(session.clone());
        Arc::new(RecordingHooks {
            session: session.as_str().to_string(),
            log: Arc::clone(&log),
        })
    })
}

fn new_parent(dir: &Path) -> (ParentInfo, SessionWriter) {
    let header = SessionHeader::new(
        SessionId::new(),
        now_ms(),
        dir.display().to_string(),
        "standard",
        Origin::User,
    );
    let writer = SessionWriter::create(dir, header).expect("create parent session");
    let parent = ParentInfo {
        session_id: writer.session_id().clone(),
        depth: 0,
        cwd: dir.to_path_buf(),
    };
    (parent, writer)
}

fn host_with_tools(
    dir: &Path,
    provider: Arc<dyn LlmProvider>,
    tools: Registry,
) -> Arc<SubagentHost> {
    Arc::new(SubagentHost::new(
        provider,
        "scripted-1",
        tools,
        dir.to_path_buf(),
    ))
}

fn spec(prompt: &str) -> SubagentSpec {
    SubagentSpec {
        prompt: prompt.to_string(),
        ..SubagentSpec::default()
    }
}

/// Take every event already buffered by a receiver.
fn drain(receiver: &mut ProgressReceiver) -> Vec<AgentProgress> {
    let mut events = Vec::new();
    while let Some(event) = receiver.try_recv() {
        events.push(event);
    }
    events
}

#[tokio::test]
async fn parent_sees_a_tool_started_while_the_child_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut tools = Registry::new();
    tools.register(Arc::new(Sleepy)).expect("register sleepy");
    let (parent, _writer) = new_parent(dir.path());
    let provider = Arc::new(Scripted::delayed(
        vec![tool_reply("sleepy", json!({})), reply("slept well")],
        Duration::from_millis(100),
    ));
    let runtime = TeamRuntime::new(host_with_tools(dir.path(), provider, tools), parent);

    let spawned = runtime
        .spawn(spec("call the sleepy tool"))
        .await
        .expect("spawn");
    let mut progress = runtime.list()[0].subscribe();

    let deadline = Instant::now() + Duration::from_secs(1);
    let mut observed = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, progress.recv()).await {
            Ok(Some(event @ AgentProgress::ToolStarted { .. })) => {
                observed = Some(event);
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }

    let Some(AgentProgress::ToolStarted { agent, call, tool }) = observed else {
        panic!("parent saw no ToolStarted within one second");
    };
    assert_eq!(agent, spawned.name);
    assert_eq!(tool, "sleepy");
    assert!(!call.as_str().is_empty());
    assert_eq!(
        runtime.list()[0].status,
        RunStatus::Running,
        "the child must still be running when the event arrives"
    );

    let handles = runtime
        .wait(
            std::slice::from_ref(&spawned.name),
            Some(Duration::from_secs(5)),
        )
        .await;
    assert_eq!(handles[0].status, RunStatus::Completed);
    assert_eq!(handles[0].tool_calls, 1);
}

#[tokio::test]
async fn finished_reports_the_final_status_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _writer) = new_parent(dir.path());
    let provider = Arc::new(Scripted::delayed(
        vec![reply("done")],
        Duration::from_millis(50),
    ));
    let runtime = TeamRuntime::new(
        host_with_tools(dir.path(), provider, Registry::new()),
        parent,
    );

    runtime.spawn(spec("finish quickly")).await.expect("spawn");
    let mut progress = runtime.list()[0].subscribe();
    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles[0].status, RunStatus::Completed);

    let finished: Vec<(String, String)> = drain(&mut progress)
        .into_iter()
        .filter_map(|event| match event {
            AgentProgress::Finished { status, reason, .. } => Some((status, reason)),
            _ => None,
        })
        .collect();
    assert_eq!(finished.len(), 1, "one terminal event per completed run");
    assert_eq!(finished[0].0, "completed");
    assert!(!finished[0].1.is_empty(), "the reason must say something");
}

#[tokio::test]
async fn a_child_finishes_without_any_progress_receiver() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _writer) = new_parent(dir.path());
    let provider = Arc::new(Scripted::delayed(
        vec![reply("ignored listener")],
        Duration::from_millis(50),
    ));
    let runtime = TeamRuntime::new(
        host_with_tools(dir.path(), provider, Registry::new()),
        parent,
    );

    runtime.spawn(spec("nobody listens")).await.expect("spawn");
    let receiver = runtime.list()[0].subscribe();
    drop(receiver);

    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles[0].status, RunStatus::Completed);
    assert_eq!(handles[0].text.as_deref(), Some("ignored listener"));
    assert_eq!(
        handles[0].progress_lagged(),
        0,
        "no receiver existed to fall behind"
    );
}

#[tokio::test]
async fn events_lost_to_a_slow_receiver_are_counted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _writer) = new_parent(dir.path());
    let provider = Arc::new(Burst {
        delay: Duration::from_millis(50),
        chunks: 16,
    });
    let host = host_with_tools(dir.path(), provider, Registry::new());
    let runtime = TeamRuntime::with_progress_capacity(host, parent, 2);

    runtime
        .spawn(spec("stream a burst of text"))
        .await
        .expect("spawn");
    let mut progress = runtime.list()[0].subscribe();

    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles[0].status, RunStatus::Completed);

    let events = drain(&mut progress);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AgentProgress::Finished { .. })),
        "the terminal event survives a lagged receiver: {events:?}"
    );
    assert!(
        handles[0].progress_lagged() > 0,
        "events dropped while the receiver was behind must be counted"
    );
    assert_eq!(progress.lagged(), handles[0].progress_lagged());
}

#[tokio::test]
async fn progress_fans_out_next_to_the_hooks_factory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _writer) = new_parent(dir.path());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(Scripted::delayed(
        vec![reply("observed by both")],
        Duration::from_millis(50),
    ));
    let host = Arc::new(
        SubagentHost::new(
            provider,
            "scripted-1",
            Registry::new(),
            dir.path().to_path_buf(),
        )
        .with_hooks_factory(recording_factory(Arc::clone(&calls), Arc::clone(&log))),
    );
    let runtime = TeamRuntime::new(host, parent);

    let spawned = runtime.spawn(spec("two sinks")).await.expect("spawn");
    let mut progress = runtime.list()[0].subscribe();
    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles[0].status, RunStatus::Completed);

    {
        let calls = calls.lock().expect("factory call log");
        assert_eq!(calls.len(), 1, "exactly one sink per child");
        assert_eq!(calls[0].as_str(), spawned.session_id.as_str());
    }
    {
        let log = log.lock().expect("hooks log");
        assert!(
            log.contains(&format!("finished:{}", spawned.session_id.as_str())),
            "the factory sink still sees run_finished: {log:?}"
        );
    }
    assert!(
        drain(&mut progress).iter().any(
            |event| matches!(event, AgentProgress::Finished { status, .. } if status == "completed")
        ),
        "the progress sink sees the same run"
    );
}
