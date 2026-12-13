//! Progress bus tests: every running child relays its live progress into one
//! session-wide channel, and `list_agents` reports how much was published.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_core::{now_ms, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall, Usage};
use drust_session::{FinishReason, Origin, RunStatus, SessionHeader, SessionWriter};
use drust_team::{AgentProgress, ParentInfo, SubagentHost, SubagentSpec, TeamRuntime, ToolKind};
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

/// A tool that stays busy long enough for the bus to carry its start.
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

async fn list_agents_text(runtime: &Arc<TeamRuntime>, dir: &Path) -> String {
    runtime
        .tool(ToolKind::ListAgents)
        .call(json!({}), &ToolContext::new(dir))
        .await
        .expect("list_agents")
        .content
}

#[tokio::test]
async fn the_bus_sees_a_tool_started_while_the_child_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut tools = Registry::new();
    tools.register(Arc::new(Sleepy)).expect("register sleepy");
    let (parent, _writer) = new_parent(dir.path());
    let provider = Arc::new(Scripted::delayed(
        vec![tool_reply("sleepy", json!({})), reply("slept well")],
        Duration::from_millis(100),
    ));
    let (bus, mut events) = tokio::sync::broadcast::channel(16);
    let runtime =
        TeamRuntime::with_progress_bus(host_with_tools(dir.path(), provider, tools), parent, bus);

    let spawned = runtime
        .spawn(spec("call the sleepy tool"))
        .await
        .expect("spawn");

    let deadline = Instant::now() + Duration::from_secs(1);
    let mut observed = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, events.recv()).await {
            Ok(Ok(event @ AgentProgress::ToolStarted { .. })) => {
                observed = Some(event);
                break;
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => break,
        }
    }

    let Some(AgentProgress::ToolStarted { agent, call, tool }) = observed else {
        panic!("the bus saw no ToolStarted within one second");
    };
    assert_eq!(agent, spawned.name);
    assert_eq!(tool, "sleepy");
    assert!(!call.as_str().is_empty());

    // The child is still busy with the sleepy tool: activity is observable
    // before the terminal task.state exists, which is the point of the bus.
    let running = runtime.list();
    assert_eq!(running[0].status, RunStatus::Running);
    assert!(
        running[0].progress_count() >= 1,
        "a published event is counted on the handle"
    );
    let text = list_agents_text(&runtime, dir.path()).await;
    assert!(
        text.contains("progress="),
        "list_agents must report published progress: {text}"
    );

    let handles = runtime
        .wait(
            std::slice::from_ref(&spawned.name),
            Some(Duration::from_secs(5)),
        )
        .await;
    assert_eq!(handles[0].status, RunStatus::Completed);
    assert_eq!(handles[0].tool_calls, 1);

    // The terminal event is relayed too, so a bus listener sees the whole
    // lifecycle and not only the tool call.
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut finished = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, events.recv()).await {
            Ok(Ok(event @ AgentProgress::Finished { .. })) => {
                finished = Some(event);
                break;
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => break,
        }
    }
    assert!(
        matches!(finished, Some(AgentProgress::Finished { ref status, .. }) if status == "completed"),
        "the bus relays the terminal event: {finished:?}"
    );
}

#[tokio::test]
async fn a_runtime_without_a_bus_reports_zero_published_events() {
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

    runtime.spawn(spec("nobody watches")).await.expect("spawn");
    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles[0].status, RunStatus::Completed);
    assert_eq!(
        handles[0].progress_count(),
        0,
        "events sent to no receiver are not published"
    );

    let text = list_agents_text(&runtime, dir.path()).await;
    assert!(
        text.contains("progress=0"),
        "an unwatched child reports progress=0: {text}"
    );
}
