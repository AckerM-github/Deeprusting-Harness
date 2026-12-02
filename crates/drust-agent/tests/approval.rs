//! What the loop writes, and does not write, when a tool needs approval.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_agent::{
    approval_id_for, AgentLoop, AllowAll, ApprovalPolicy, ApprovalRequest, Approver, DenyAll,
};
use drust_core::{CallId, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall};
use drust_session::{
    fold, read_session, ApprovalDecidedData, ApprovalOutcome, ApprovalRequestedData, Event,
    EventKind, FinishReason, LoadedSession, Origin, RunStatus, SessionHeader, SessionWriter,
    ToolResultData,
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

fn tool_reply() -> ModelReply {
    reply(
        "",
        vec![ToolCall {
            id: "remote-1".to_string(),
            name: "danger".to_string(),
            arguments: "{\"target\":\"world\"}".to_string(),
        }],
        FinishReason::ToolCalls,
    )
}

fn done_reply() -> ModelReply {
    reply("done", vec![], FinishReason::Stop)
}

/// A tool that always needs approval and counts how often it actually ran.
struct Danger {
    executed: Arc<AtomicUsize>,
}

impl Danger {
    fn new(executed: Arc<AtomicUsize>) -> Self {
        Self { executed }
    }
}

#[async_trait]
impl Tool for Danger {
    fn name(&self) -> &str {
        "danger"
    }

    fn description(&self) -> &str {
        "does something a human may want to approve"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"target": {"type": "string"}}})
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        true
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.executed.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutcome::ok("ran"))
    }
}

/// An approver that never answers, so only the timeout can settle the request.
struct NeverApprover;

#[async_trait]
impl Approver for NeverApprover {
    async fn decide(&self, _request: &ApprovalRequest) -> ApprovalOutcome {
        std::future::pending::<()>().await;
        ApprovalOutcome::Allowed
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

fn requests(events: &[Event]) -> Vec<&ApprovalRequestedData> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ApprovalRequested(data) => Some(data),
            _ => None,
        })
        .collect()
}

fn decisions(events: &[Event]) -> Vec<&ApprovalDecidedData> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::ApprovalDecided(data) => Some(data),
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

fn danger_registry(executed: Arc<AtomicUsize>) -> Registry {
    let mut tools = Registry::new();
    tools
        .register(Arc::new(Danger::new(executed)))
        .expect("register danger");
    tools
}

#[tokio::test]
async fn allow_policy_runs_the_tool_without_approval_events() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let executed = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(Scripted::new(vec![tool_reply(), done_reply()]));
    let agent = AgentLoop::new(provider, "scripted-1", danger_registry(executed.clone()))
        .with_approval(ApprovalPolicy::Allow);

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(executed.load(Ordering::SeqCst), 1);

    let names = event_names(&writer);
    assert!(
        !names.iter().any(|name| name.starts_with("approval.")),
        "allow policy must not write approval events: {names:?}"
    );
}

#[tokio::test]
async fn deny_policy_skips_the_tool_and_pairs_the_result() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let executed = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(Scripted::new(vec![tool_reply(), done_reply()]));
    let agent = AgentLoop::new(provider, "scripted-1", danger_registry(executed.clone()))
        .with_approval(ApprovalPolicy::Deny);

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(
        executed.load(Ordering::SeqCst),
        0,
        "denied tool must not run"
    );

    let names = event_names(&writer);
    assert!(
        !names.iter().any(|name| name.starts_with("approval.")),
        "deny policy must not write approval events: {names:?}"
    );

    let loaded = load(&writer);
    let results = results(&loaded.events);
    assert_eq!(results.len(), 1, "every call needs a paired result");
    assert!(results[0].message.is_error);
    assert_eq!(results[0].error_code.as_deref(), Some("approval_rejected"));

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty());
}

#[tokio::test]
async fn ask_with_allow_all_records_request_and_decision() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let executed = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(Scripted::new(vec![tool_reply(), done_reply()]));
    let agent = AgentLoop::new(provider, "scripted-1", danger_registry(executed.clone()))
        .with_approval(ApprovalPolicy::Ask {
            approver: Arc::new(AllowAll),
            timeout: None,
        });

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(executed.load(Ordering::SeqCst), 1);

    let loaded = load(&writer);
    let requests = requests(&loaded.events);
    let decisions = decisions(&loaded.events);
    assert_eq!(requests.len(), 1);
    assert_eq!(decisions.len(), 1);
    assert_eq!(requests[0].tool_name, "danger");
    assert_eq!(requests[0].approval_id, decisions[0].approval_id);
    assert_eq!(decisions[0].outcome, ApprovalOutcome::Allowed);

    let requested_at = loaded
        .events
        .iter()
        .position(|event| matches!(event.kind, EventKind::ApprovalRequested(_)))
        .expect("requested event");
    let decided_at = loaded
        .events
        .iter()
        .position(|event| matches!(event.kind, EventKind::ApprovalDecided(_)))
        .expect("decided event");
    assert_eq!(
        decided_at,
        requested_at + 1,
        "the decision must immediately follow its request"
    );

    let results = results(&loaded.events);
    assert_eq!(results.len(), 1);
    assert!(!results[0].message.is_error);
    assert!(results[0].error_code.is_none());
}

#[tokio::test]
async fn ask_with_deny_all_records_rejection_and_skips_the_tool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let executed = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(Scripted::new(vec![tool_reply(), done_reply()]));
    let agent = AgentLoop::new(provider, "scripted-1", danger_registry(executed.clone()))
        .with_approval(ApprovalPolicy::Ask {
            approver: Arc::new(DenyAll),
            timeout: None,
        });

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(executed.load(Ordering::SeqCst), 0);

    let loaded = load(&writer);
    let decisions = decisions(&loaded.events);
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].outcome, ApprovalOutcome::Rejected);

    let results = results(&loaded.events);
    assert_eq!(results.len(), 1);
    assert!(results[0].message.is_error);
    assert_eq!(results[0].error_code.as_deref(), Some("approval_rejected"));
}

#[tokio::test]
async fn ask_with_timeout_records_unavailable_and_skips_the_tool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let executed = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(Scripted::new(vec![tool_reply(), done_reply()]));
    let agent = AgentLoop::new(provider, "scripted-1", danger_registry(executed.clone()))
        .with_approval(ApprovalPolicy::Ask {
            approver: Arc::new(NeverApprover),
            timeout: Some(Duration::from_millis(50)),
        });

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(executed.load(Ordering::SeqCst), 0);

    let loaded = load(&writer);
    let decisions = decisions(&loaded.events);
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].outcome, ApprovalOutcome::Unavailable);

    let results = results(&loaded.events);
    assert_eq!(results.len(), 1);
    assert!(results[0].message.is_error);
    assert_eq!(
        results[0].error_code.as_deref(),
        Some("approval_unavailable")
    );
}

#[test]
fn approval_id_is_deterministic_and_well_formed() {
    let call = CallId::new();
    let first = approval_id_for(&call);
    assert_eq!(first, approval_id_for(&call));
    assert_eq!(first, approval_id_for(&call.clone()));

    let hex = first.strip_prefix("apv_").expect("apv_ prefix");
    assert_eq!(hex.len(), 16, "expected 16 hex digits, got {hex:?}");
    assert!(
        hex.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "expected lowercase hex, got {hex:?}"
    );
    assert_ne!(first, approval_id_for(&CallId::new()));
}

#[tokio::test]
async fn ask_run_keeps_the_log_foldable_and_records_the_decision() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let executed = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(Scripted::new(vec![tool_reply(), done_reply()]));
    let agent = AgentLoop::new(provider, "scripted-1", danger_registry(executed.clone()))
        .with_approval(ApprovalPolicy::Ask {
            approver: Arc::new(AllowAll),
            timeout: None,
        });
    agent.run(&mut writer, "go").await.expect("run");

    let loaded = load(&writer);
    let seqs: Vec<u64> = loaded.events.iter().map(|event| event.seq).collect();
    let expected: Vec<u64> = (1..=loaded.events.len() as u64).collect();
    assert_eq!(seqs, expected, "seq must stay contiguous from 1");

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "fold issues: {:?}", view.issues);
    assert!(view.pending_approvals.is_empty());
    assert_eq!(view.last_seq, loaded.events.len() as u64);

    let checkpoint = loaded
        .events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::RunCheckpoint(data) => Some(data),
            _ => None,
        })
        .expect("final checkpoint");
    assert_eq!(checkpoint.approvals.len(), 1);
    assert_eq!(checkpoint.approvals[0].outcome, ApprovalOutcome::Allowed);

    let requests = requests(&loaded.events);
    assert_eq!(requests.len(), 1);
    assert_eq!(checkpoint.approvals[0].approval_id, requests[0].approval_id);
}
