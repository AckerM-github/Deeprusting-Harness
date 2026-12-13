//! Background subagent tests: spawn returns at once, then list, wait, message,
//! and interrupt drive the children.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::json;

use drust_core::{now_ms, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, Usage};
use drust_session::{
    read_session, EventKind, FinishReason, Origin, RunStatus, SessionHeader, SessionWriter,
};
use drust_team::{ParentInfo, SubagentHost, SubagentSpec, TeamError, TeamRuntime, ToolKind};
use drust_tools::{Registry, ToolContext};

/// A provider that hands out pre-written replies in order.
struct Scripted {
    replies: Mutex<VecDeque<ModelReply>>,
}

impl Scripted {
    fn new(replies: Vec<ModelReply>) -> Self {
        Self {
            replies: Mutex::new(VecDeque::from(replies)),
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

/// A provider that sleeps, tracking how many streams overlap.
struct Slow {
    delay: Duration,
    current: AtomicUsize,
    peak: AtomicUsize,
}

impl Slow {
    fn new(delay: Duration) -> Self {
        Self {
            delay,
            current: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        }
    }

    fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl LlmProvider for Slow {
    fn name(&self) -> &str {
        "slow"
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> std::result::Result<ModelReply, LlmError> {
        let now = self.current.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        self.current.fetch_sub(1, Ordering::SeqCst);
        let reply = reply("slow done");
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

fn spec(prompt: &str) -> SubagentSpec {
    SubagentSpec {
        prompt: prompt.to_string(),
        ..SubagentSpec::default()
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

fn host(dir: &Path, provider: Arc<dyn LlmProvider>) -> Arc<SubagentHost> {
    Arc::new(SubagentHost::new(
        provider,
        "scripted-1",
        Registry::new(),
        dir.to_path_buf(),
    ))
}

fn new_runtime(dir: &Path, provider: Arc<dyn LlmProvider>) -> Arc<TeamRuntime> {
    let (parent, _writer) = new_parent(dir);
    TeamRuntime::new(host(dir, provider), parent)
}

fn session_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .expect("read dir")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .count()
}

/// Every user message a child session recorded, in order.
fn user_messages(dir: &Path, id: &SessionId) -> Vec<String> {
    let loaded = read_session(dir, id.clone()).expect("read child session");
    loaded
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::UserMessage(data) => Some(data.message.text()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn spawn_returns_at_once_and_registers_a_running_agent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = new_runtime(dir.path(), Arc::new(Slow::new(Duration::from_millis(200))));

    let started = Instant::now();
    let spawned = runtime.spawn(spec("do the work")).await.expect("spawn");
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_millis(100),
        "spawn waited for the child: {elapsed:?}"
    );
    assert_eq!(spawned.name, "agent-1");
    assert_eq!(spawned.task_id, spawned.session_id.as_str());

    let listed = runtime.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "agent-1");
    assert_eq!(listed[0].session_id, spawned.session_id);
    assert_eq!(listed[0].status, RunStatus::Running);
    assert!(listed[0].text.is_none());

    // The child must not dead-end the test: let it finish.
    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles[0].status, RunStatus::Completed);
}

#[tokio::test]
async fn wait_reports_the_final_text_and_usage() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = new_runtime(
        dir.path(),
        Arc::new(Scripted::new(vec![reply("the answer")])),
    );
    let spawned = runtime.spawn(spec("answer me")).await.expect("spawn");

    let handles = runtime
        .wait(
            std::slice::from_ref(&spawned.name),
            Some(Duration::from_secs(5)),
        )
        .await;
    assert_eq!(handles.len(), 1);
    let handle = &handles[0];
    assert_eq!(handle.status, RunStatus::Completed);
    assert_eq!(handle.text.as_deref(), Some("the answer"));
    assert_eq!(handle.steps, 1);
    assert_eq!(handle.tool_calls, 0);
    assert_eq!(handle.input_tokens, 10);
    assert_eq!(handle.output_tokens, 5);
    assert_eq!(handle.name, "agent-1");
}

#[tokio::test]
async fn two_agents_run_concurrently_and_both_finish() {
    let dir = tempfile::tempdir().expect("tempdir");
    let slow = Arc::new(Slow::new(Duration::from_millis(150)));
    let runtime = new_runtime(dir.path(), slow.clone());

    let first = runtime
        .spawn(spec("first task"))
        .await
        .expect("spawn first");
    let second = runtime
        .spawn(spec("second task"))
        .await
        .expect("spawn second");
    assert_eq!(first.name, "agent-1");
    assert_eq!(second.name, "agent-2");
    assert_ne!(first.session_id, second.session_id);
    assert_eq!(runtime.list().len(), 2);

    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles.len(), 2);
    assert!(handles.iter().all(|h| h.status == RunStatus::Completed));
    assert!(
        slow.peak() >= 2,
        "children did not overlap, peak was {}",
        slow.peak()
    );
}

#[tokio::test]
async fn wait_agent_records_terminal_states_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = new_runtime(
        dir.path(),
        Arc::new(Scripted::new(vec![
            reply("first done"),
            reply("second done"),
        ])),
    );
    let wait = runtime.tool(ToolKind::WaitAgent);
    let ctx = ToolContext::new(dir.path());
    let first = runtime
        .spawn(spec("first task"))
        .await
        .expect("spawn first");
    let second = runtime
        .spawn(spec("second task"))
        .await
        .expect("spawn second");
    let names = vec![first.name.clone(), second.name.clone()];

    let outcome = wait
        .call(json!({ "names": names, "timeout_ms": 5000 }), &ctx)
        .await
        .expect("wait");
    assert!(!outcome.is_error);
    let states: Vec<_> = outcome
        .effects
        .iter()
        .filter(|effect| effect.kind == "task.state")
        .collect();
    assert_eq!(states.len(), 2, "each finished child is reported once");
    let titles = ["first task", "second task"];
    for ((effect, spawned), title) in states.iter().zip([&first, &second]).zip(titles) {
        assert_eq!(effect.data["task_id"], spawned.task_id);
        assert_eq!(effect.data["status"], "completed");
        assert_eq!(effect.data["title"], title);
    }

    let again = wait
        .call(json!({ "names": names, "timeout_ms": 5000 }), &ctx)
        .await
        .expect("wait again");
    assert!(
        again.effects.is_empty(),
        "a terminal state is reported once, not on every snapshot"
    );
}

#[tokio::test]
async fn interrupt_stops_a_running_agent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = new_runtime(dir.path(), Arc::new(Slow::new(Duration::from_secs(5))));
    runtime.spawn(spec("long job")).await.expect("spawn");

    tokio::time::sleep(Duration::from_millis(50)).await;
    let started = Instant::now();
    runtime.interrupt("agent-1").await.expect("interrupt");
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(3),
        "interrupt took {elapsed:?}"
    );
    let listed = runtime.list();
    assert_eq!(listed[0].status, RunStatus::Cancelled);
}

#[tokio::test]
async fn send_to_a_finished_agent_is_unknown() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = new_runtime(dir.path(), Arc::new(Scripted::new(vec![reply("done")])));
    runtime.spawn(spec("quick job")).await.expect("spawn");
    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles[0].status, RunStatus::Completed);

    let err = runtime
        .send("agent-1", "one more thing")
        .await
        .expect_err("a finished agent cannot take messages");
    assert!(matches!(err, TeamError::UnknownAgent { ref name } if name == "agent-1"));

    let err = runtime
        .send("agent-9", "hello")
        .await
        .expect_err("an unknown name cannot be messaged");
    assert!(matches!(err, TeamError::UnknownAgent { ref name } if name == "agent-9"));
}

#[tokio::test]
async fn send_lands_as_the_next_user_turn() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = new_runtime(
        dir.path(),
        Arc::new(Scripted::new(vec![reply("first"), reply("second")])),
    );
    let spawned = runtime.spawn(spec("start here")).await.expect("spawn");

    runtime
        .send("agent-1", "keep going")
        .await
        .expect("send to a running agent");

    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles[0].status, RunStatus::Completed);
    assert_eq!(handles[0].steps, 2);
    assert_eq!(handles[0].text.as_deref(), Some("second"));

    let messages = user_messages(dir.path(), &spawned.session_id);
    assert_eq!(
        messages,
        vec!["start here".to_string(), "keep going".to_string()]
    );
}

#[tokio::test]
async fn wait_times_out_with_the_current_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = new_runtime(dir.path(), Arc::new(Slow::new(Duration::from_millis(600))));
    runtime.spawn(spec("slow job")).await.expect("spawn");

    let started = Instant::now();
    let handles = runtime.wait(&[], Some(Duration::from_millis(50))).await;
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_millis(400),
        "wait ignored its timeout: {elapsed:?}"
    );
    assert_eq!(handles.len(), 1);
    assert_eq!(handles[0].status, RunStatus::Running);
    assert!(handles[0].text.is_none());
}

#[tokio::test]
async fn list_agents_tool_reports_every_agent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = new_runtime(dir.path(), Arc::new(Scripted::new(vec![reply("done")])));
    runtime.spawn(spec("list me")).await.expect("spawn");
    runtime.wait(&[], Some(Duration::from_secs(5))).await;

    let tool = runtime.tool(ToolKind::ListAgents);
    assert_eq!(tool.name(), "list_agents");
    assert!(tool.parallel_safe());
    let outcome = tool
        .call(json!({}), &ToolContext::new(dir.path()))
        .await
        .expect("list_agents");
    assert!(!outcome.is_error);
    assert!(outcome.content.contains("agent-1"), "{}", outcome.content);
    assert!(outcome.content.contains("completed"), "{}", outcome.content);
    assert!(outcome.content.contains("session="), "{}", outcome.content);

    // A runtime with no children says so instead of returning an empty string.
    let empty = new_runtime(dir.path(), Arc::new(Scripted::new(Vec::new())));
    let outcome = empty
        .tool(ToolKind::ListAgents)
        .call(json!({}), &ToolContext::new(dir.path()))
        .await
        .expect("list_agents");
    assert_eq!(outcome.content, "(no agents)");

    // Every tool the runtime offers, with the names DSH uses.
    let expected = [
        "spawn_agent",
        "wait_agent",
        "list_agents",
        "send_message",
        "interrupt_agent",
    ];
    let names: Vec<String> = ToolKind::ALL
        .iter()
        .map(|kind| runtime.tool(*kind).name().to_string())
        .collect();
    assert_eq!(names, expected.map(str::to_string));
}

#[tokio::test]
async fn spawn_refuses_to_exceed_the_depth_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut parent, _writer) = new_parent(dir.path());
    parent.depth = 1;
    let host = Arc::new(
        SubagentHost::new(
            Arc::new(Scripted::new(vec![reply("never used")])),
            "scripted-1",
            Registry::new(),
            dir.path().to_path_buf(),
        )
        .with_max_depth(1),
    );
    let runtime = TeamRuntime::new(host, parent);

    let before = session_files(dir.path());
    let err = runtime
        .spawn(spec("too deep"))
        .await
        .expect_err("depth limit must refuse the spawn");
    assert!(matches!(err, TeamError::DepthExceeded { max: 1 }));
    assert_eq!(session_files(dir.path()), before);
    assert!(runtime.list().is_empty());
}

#[tokio::test]
async fn spawn_agent_tool_reports_a_running_task_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = new_runtime(dir.path(), Arc::new(Slow::new(Duration::from_millis(200))));
    let tool = runtime.tool(ToolKind::SpawnAgent);
    assert_eq!(tool.name(), "spawn_agent");

    let prompt = "  first task needs a careful look at the parser\nand then at the lexer as well  ";
    let outcome = tool
        .call(json!({"prompt": prompt}), &ToolContext::new(dir.path()))
        .await
        .expect("spawn_agent");

    assert!(!outcome.is_error);
    assert!(
        outcome
            .content
            .starts_with("spawned agent-1 (session session-"),
        "{}",
        outcome.content
    );
    assert!(outcome.content.ends_with(')'), "{}", outcome.content);
    assert_eq!(outcome.effects.len(), 1);
    let effect = &outcome.effects[0];
    assert_eq!(effect.kind, "task.state");
    assert_eq!(effect.data["status"], json!("running"));
    assert_eq!(effect.data["detail"], json!(null));
    assert_eq!(
        effect.data["task_id"],
        json!(runtime.list()[0].session_id.as_str())
    );

    let collapsed = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let expected: String = collapsed.chars().take(40).collect();
    assert_eq!(effect.data["title"], json!(expected));

    runtime.interrupt("agent-1").await.expect("interrupt");
}
