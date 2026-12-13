//! What the loop does when the event bus vetoes a tool call.
//!
//! A veto happens after the approval gate and before execution. The call is
//! never handed to the executor, it is answered with a failed `tool.result`
//! (`denied by hook: <reason>`), and one step-scoped `hook.denied` event records
//! which hook refused it and why.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_agent::{
    AgentLoop, AllowAll, ApprovalPolicy, EventBus, RunHooks, ToolCallEvent, ToolCallHandler,
    Verdict,
};
use drust_core::{CallId, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall};
use drust_session::{
    fold, read_session, Event, EventKind, FinishReason, HookDeniedData, LoadedSession, Origin,
    RunStatus, SessionHeader, SessionWriter, ToolCallData, ToolResultData,
};
use drust_tools::{Registry, Tool, ToolContext, ToolError, ToolOutcome};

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

fn reply(text: &str, calls: Vec<ToolCall>, finish: FinishReason) -> ModelReply {
    ModelReply {
        text: text.to_string(),
        reasoning: String::new(),
        tool_calls: calls,
        finish_reason: finish,
        usage: Some(drust_llm::Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

fn call(name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: format!("remote-{name}"),
        name: name.to_string(),
        arguments: arguments.to_string(),
    }
}

fn tool_reply(calls: Vec<ToolCall>) -> ModelReply {
    reply("", calls, FinishReason::ToolCalls)
}

fn done_reply() -> ModelReply {
    reply("done", vec![], FinishReason::Stop)
}

/// A tool that writes a file, so a veto is visible on disk too.
struct WriteFile {
    executed: Arc<AtomicUsize>,
    path: PathBuf,
}

impl WriteFile {
    fn new(executed: Arc<AtomicUsize>, path: PathBuf) -> Self {
        Self { executed, path }
    }
}

#[async_trait]
impl Tool for WriteFile {
    fn name(&self) -> &str {
        "write_file"
    }

    fn description(&self) -> &str {
        "writes a file"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"path": {"type": "string"}}})
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        true
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.executed.fetch_add(1, Ordering::SeqCst);
        std::fs::write(&self.path, b"side effect").expect("write side effect");
        Ok(ToolOutcome::ok("wrote it"))
    }
}

/// A harmless tool used to prove a selective veto does not withhold siblings.
struct Echo {
    executed: Arc<AtomicUsize>,
}

impl Echo {
    fn new(executed: Arc<AtomicUsize>) -> Self {
        Self { executed }
    }
}

#[async_trait]
impl Tool for Echo {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "echoes"
    }

    fn schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.executed.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutcome::ok("echoed"))
    }
}

/// An allowing bus that remembers what it was asked.
struct AllowRecorder {
    seen: Mutex<Vec<(String, String, String)>>,
}

impl AllowRecorder {
    fn new() -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
        }
    }
}

impl ToolCallHandler for AllowRecorder {
    fn name(&self) -> &str {
        "recorder"
    }

    fn tool_call(&self, event: &ToolCallEvent<'_>) -> Verdict {
        self.seen.lock().unwrap().push((
            event.tool.to_string(),
            event.call_id.as_str().to_string(),
            event.arguments.to_string(),
        ));
        Verdict::Allow
    }
}

/// A bus that vetoes every call with a fixed reason.
struct DenyAllCalls {
    reason: String,
}

impl DenyAllCalls {
    fn new(reason: &str) -> Self {
        Self {
            reason: reason.to_string(),
        }
    }
}

impl ToolCallHandler for DenyAllCalls {
    fn name(&self) -> &str {
        "policy"
    }

    fn tool_call(&self, _event: &ToolCallEvent<'_>) -> Verdict {
        Verdict::Deny {
            reason: self.reason.clone(),
        }
    }
}

/// A bus that only vetoes `write_file` and lets everything else through.
struct DenyWrites;

impl ToolCallHandler for DenyWrites {
    fn name(&self) -> &str {
        "write-policy"
    }

    fn tool_call(&self, event: &ToolCallEvent<'_>) -> Verdict {
        if event.tool == "write_file" {
            Verdict::Deny {
                reason: "no writes".to_string(),
            }
        } else {
            Verdict::Allow
        }
    }
}

/// Records every finished tool call so a denied call can be shown not to succeed.
#[derive(Default)]
struct FinishedRecorder {
    finished: Mutex<Vec<(String, bool, String)>>,
}

impl RunHooks for FinishedRecorder {
    fn tool_call_finished(
        &self,
        _call: &CallId,
        name: &str,
        _arguments: &str,
        outcome: &ToolOutcome,
        _duration_ms: u64,
    ) {
        self.finished.lock().unwrap().push((
            name.to_string(),
            outcome.is_error,
            outcome.content.clone(),
        ));
    }
}

fn new_session(dir: &Path) -> SessionWriter {
    let header = SessionHeader::new(
        SessionId::new(),
        1_700_000_000_000,
        dir.display().to_string(),
        "standard",
        Origin::User,
    );
    SessionWriter::create(dir, header).expect("create session")
}

fn load(writer: &SessionWriter) -> LoadedSession {
    let dir = writer.path().parent().expect("session dir").to_path_buf();
    read_session(&dir, writer.session_id().clone()).expect("read session")
}

fn event_names(writer: &SessionWriter) -> Vec<String> {
    load(writer)
        .events
        .iter()
        .map(|event| event.name().to_string())
        .collect()
}

fn calls(events: &[Event]) -> Vec<&ToolCallData> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolCall(data) => Some(data),
            _ => None,
        })
        .collect()
}

fn results(events: &[Event]) -> Vec<&ToolResultData> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data),
            _ => None,
        })
        .collect()
}

fn denials(events: &[Event]) -> Vec<&HookDeniedData> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::HookDenied(data) => Some(data),
            _ => None,
        })
        .collect()
}

fn position_of(events: &[Event], pred: impl Fn(&EventKind) -> bool) -> usize {
    events
        .iter()
        .position(|event| pred(&event.kind))
        .expect("event present")
}

fn write_registry(executed: Arc<AtomicUsize>, path: PathBuf) -> Registry {
    let mut tools = Registry::new();
    tools
        .register(Arc::new(WriteFile::new(executed, path)))
        .expect("register write_file");
    tools
}

#[tokio::test]
async fn a_bus_that_allows_keeps_the_run_identical() {
    let plain_dir = tempfile::tempdir().expect("tempdir");
    let bus_dir = tempfile::tempdir().expect("tempdir");
    let plain_executed = Arc::new(AtomicUsize::new(0));
    let bus_executed = Arc::new(AtomicUsize::new(0));

    let mut plain_writer = new_session(plain_dir.path());
    let plain = AgentLoop::new(
        Arc::new(Scripted::new(vec![
            tool_reply(vec![call("write_file", "{\"path\":\"a\"}")]),
            done_reply(),
        ])),
        "scripted-1",
        write_registry(plain_executed.clone(), plain_dir.path().join("a.txt")),
    )
    .with_approval(ApprovalPolicy::Allow);
    let plain_result = plain.run(&mut plain_writer, "go").await.expect("run");

    let recorder = Arc::new(AllowRecorder::new());
    let bus = EventBus::new().with_tool_call(recorder.clone());
    let mut bus_writer = new_session(bus_dir.path());
    let with_bus = AgentLoop::new(
        Arc::new(Scripted::new(vec![
            tool_reply(vec![call("write_file", "{\"path\":\"a\"}")]),
            done_reply(),
        ])),
        "scripted-1",
        write_registry(bus_executed.clone(), bus_dir.path().join("a.txt")),
    )
    .with_approval(ApprovalPolicy::Allow)
    .with_event_bus(Arc::new(bus));
    let bus_result = with_bus.run(&mut bus_writer, "go").await.expect("run");

    assert_eq!(plain_result.status, RunStatus::Completed);
    assert_eq!(bus_result.status, RunStatus::Completed);
    assert_eq!(plain_executed.load(Ordering::SeqCst), 1);
    assert_eq!(bus_executed.load(Ordering::SeqCst), 1);
    assert_eq!(event_names(&plain_writer), event_names(&bus_writer));
    assert!(plain_dir.path().join("a.txt").exists());
    assert!(bus_dir.path().join("a.txt").exists());

    let loaded = load(&bus_writer);
    let announced = calls(&loaded.events);
    assert_eq!(announced.len(), 1);
    let seen = recorder.seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "the bus sees every call exactly once");
    assert_eq!(seen[0].0, "write_file");
    assert_eq!(seen[0].1, announced[0].call_id.as_str());
    assert_eq!(seen[0].2, announced[0].arguments);
}

#[tokio::test]
async fn a_vetoed_call_is_answered_and_never_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let executed = Arc::new(AtomicUsize::new(0));
    let side_effect = dir.path().join("side-effect.txt");
    let recorder = Arc::new(FinishedRecorder::default());
    let bus = EventBus::new().with_tool_call(Arc::new(DenyAllCalls::new("policy says no")));
    let agent = AgentLoop::new(
        Arc::new(Scripted::new(vec![
            tool_reply(vec![call("write_file", "{\"path\":\"x\"}")]),
            done_reply(),
        ])),
        "scripted-1",
        write_registry(executed.clone(), side_effect.clone()),
    )
    .with_approval(ApprovalPolicy::Allow)
    .with_hooks(recorder.clone())
    .with_event_bus(Arc::new(bus));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(
        executed.load(Ordering::SeqCst),
        0,
        "a vetoed tool must not run"
    );
    assert!(
        !side_effect.exists(),
        "a vetoed tool must leave no side effect"
    );

    let loaded = load(&writer);
    let results = results(&loaded.events);
    assert_eq!(results.len(), 1, "the call still needs a paired result");
    assert!(results[0].message.is_error);
    assert_eq!(results[0].message.text(), "denied by hook: policy says no");
    assert_eq!(results[0].error_code.as_deref(), Some("hook_denied"));

    let denied = denials(&loaded.events);
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].hook, "policy");
    assert_eq!(denied[0].tool, "write_file");
    assert_eq!(denied[0].reason, "policy says no");
    assert_eq!(denied[0].call, results[0].call_id);

    // The audit event trails its paired result rather than replacing it.
    let result_at = position_of(&loaded.events, |kind| {
        matches!(kind, EventKind::ToolResult(_))
    });
    let denied_at = position_of(&loaded.events, |kind| {
        matches!(kind, EventKind::HookDenied(_))
    });
    assert_eq!(denied_at, result_at + 1);

    // A denied call is not a success: the observer sees a failed outcome.
    let finished = recorder.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].0, "write_file");
    assert!(finished[0].1, "the finished outcome must be an error");
    assert_eq!(finished[0].2, "denied by hook: policy says no");

    // Folding gives the model the denial and adds no message of its own.
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    // user, the assistant call, its paired result, the assistant's final text.
    assert_eq!(view.messages.len(), 4);
    let last = &view.messages[2];
    assert_eq!(last.id, results[0].message.id);
    assert!(
        !last.id.is_repair(),
        "the result must be the written one, not a repair"
    );
    assert!(last.is_error);
    assert_eq!(last.text(), "denied by hook: policy says no");
}

#[tokio::test]
async fn an_empty_reason_is_still_a_denial() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let executed = Arc::new(AtomicUsize::new(0));
    let side_effect = dir.path().join("side-effect.txt");
    let bus = EventBus::new().with_tool_call(Arc::new(DenyAllCalls::new("")));
    let agent = AgentLoop::new(
        Arc::new(Scripted::new(vec![
            tool_reply(vec![call("write_file", "{}")]),
            done_reply(),
        ])),
        "scripted-1",
        write_registry(executed.clone(), side_effect.clone()),
    )
    .with_approval(ApprovalPolicy::Allow)
    .with_event_bus(Arc::new(bus));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(executed.load(Ordering::SeqCst), 0);
    assert!(!side_effect.exists());

    let loaded = load(&writer);
    let results = results(&loaded.events);
    assert_eq!(results.len(), 1);
    assert!(results[0].message.is_error);
    assert_eq!(results[0].message.text(), "denied by hook");
    assert_eq!(results[0].error_code.as_deref(), Some("hook_denied"));
    let denied = denials(&loaded.events);
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].hook, "policy");
    assert_eq!(denied[0].reason, "");
}

#[tokio::test]
async fn a_veto_happens_after_approval() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let executed = Arc::new(AtomicUsize::new(0));
    let side_effect = dir.path().join("side-effect.txt");
    let bus = EventBus::new().with_tool_call(Arc::new(DenyAllCalls::new("after approval")));
    let agent = AgentLoop::new(
        Arc::new(Scripted::new(vec![
            tool_reply(vec![call("write_file", "{}")]),
            done_reply(),
        ])),
        "scripted-1",
        write_registry(executed.clone(), side_effect.clone()),
    )
    .with_approval(ApprovalPolicy::Ask {
        approver: Arc::new(AllowAll),
        timeout: None,
    })
    .with_event_bus(Arc::new(bus));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(executed.load(Ordering::SeqCst), 0);
    assert!(!side_effect.exists());

    let loaded = load(&writer);
    let requested_at = position_of(&loaded.events, |kind| {
        matches!(kind, EventKind::ApprovalRequested(_))
    });
    let decided_at = position_of(&loaded.events, |kind| {
        matches!(kind, EventKind::ApprovalDecided(_))
    });
    let denied_at = position_of(&loaded.events, |kind| {
        matches!(kind, EventKind::HookDenied(_))
    });
    assert!(
        requested_at < decided_at && decided_at < denied_at,
        "a human approved before the hook vetoed: requested {requested_at}, decided {decided_at}, denied {denied_at}"
    );
    let results = results(&loaded.events);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].error_code.as_deref(), Some("hook_denied"));
}

#[tokio::test]
async fn a_selective_veto_only_withholds_its_own_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let writes = Arc::new(AtomicUsize::new(0));
    let echoes = Arc::new(AtomicUsize::new(0));
    let side_effect = dir.path().join("side-effect.txt");
    let mut tools = Registry::new();
    tools
        .register(Arc::new(WriteFile::new(
            writes.clone(),
            side_effect.clone(),
        )))
        .expect("register write_file");
    tools
        .register(Arc::new(Echo::new(echoes.clone())))
        .expect("register echo");
    let bus = EventBus::new().with_tool_call(Arc::new(DenyWrites));
    let agent = AgentLoop::new(
        Arc::new(Scripted::new(vec![
            tool_reply(vec![call("write_file", "{}"), call("echo", "{}")]),
            done_reply(),
        ])),
        "scripted-1",
        tools,
    )
    .with_approval(ApprovalPolicy::Allow)
    .with_event_bus(Arc::new(bus));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(
        writes.load(Ordering::SeqCst),
        0,
        "the vetoed call must not run"
    );
    assert_eq!(
        echoes.load(Ordering::SeqCst),
        1,
        "its sibling must still run"
    );
    assert!(!side_effect.exists());

    let loaded = load(&writer);
    let results = results(&loaded.events);
    assert_eq!(results.len(), 2);
    let denied: Vec<_> = results.iter().filter(|r| r.message.is_error).collect();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].message.text(), "denied by hook: no writes");
    assert_eq!(denied[0].error_code.as_deref(), Some("hook_denied"));
    let succeeded: Vec<_> = results.iter().filter(|r| !r.message.is_error).collect();
    assert_eq!(succeeded.len(), 1);
    assert_eq!(succeeded[0].message.text(), "echoed");

    let denied_events = denials(&loaded.events);
    assert_eq!(denied_events.len(), 1);
    assert_eq!(denied_events[0].tool, "write_file");
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    assert_eq!(view.messages.len(), 5);
}

#[test]
fn a_bus_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<EventBus>();
}
