//! `team` 工具的集成测试：扇出、并发上限、取消、沙箱与审批继承。
//!
//! 用脚本化 provider 验证每个任务各起一个子会话、效果顺序满足 fold 的期望，
//! 并确认取消父 turn 能及时停掉正在跑的子代理。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_agent::ApprovalPolicy;
use drust_core::{now_ms, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall, Usage};
use drust_session::event::ToolResultData;
use drust_session::{read_session, EventKind, FinishReason, Origin, SessionHeader, SessionWriter};
use drust_team::{ParentInfo, SubagentHost};
use drust_tools::{Registry, Result as ToolResult, Tool, ToolContext, ToolOutcome};

/// 按顺序发放预写回复的 provider。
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

/// 会睡眠的 provider，并记录同时进行的 stream 峰值，用于验证并发上限。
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

fn new_parent(dir: &std::path::Path) -> (ParentInfo, SessionWriter) {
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

fn host(
    dir: &std::path::Path,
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

/// 报告子循环是否给了它沙箱的工具。
struct Probe;

#[async_trait]
impl Tool for Probe {
    fn name(&self) -> &str {
        "probe"
    }

    fn description(&self) -> &str {
        "report whether a sandbox is attached"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn call(&self, _args: Value, ctx: &ToolContext) -> ToolResult<ToolOutcome> {
        let text = if ctx.sandbox().is_some() {
            "sandboxed"
        } else {
            "bare"
        };
        Ok(ToolOutcome::ok(text))
    }
}

/// 总是要求审批的工具。
struct Gated;

#[async_trait]
impl Tool for Gated {
    fn name(&self) -> &str {
        "gated"
    }

    fn description(&self) -> &str {
        "a tool that requires approval"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        true
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> ToolResult<ToolOutcome> {
        Ok(ToolOutcome::ok("ran"))
    }
}

fn child_tool_result(dir: &std::path::Path, id: &SessionId) -> ToolResultData {
    let loaded = read_session(dir, id.clone()).expect("read child session");
    loaded
        .events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data.clone()),
            _ => None,
        })
        .expect("child log has a tool result")
}

/// 每个任务各起一个子会话，并产出六条顺序正确的效果。
#[tokio::test]
async fn team_tool_runs_every_task_in_its_own_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let host = host(
        dir.path(),
        Arc::new(Scripted::new(vec![reply("first"), reply("second")])),
        Registry::new(),
    );
    let tool = host.team_tool(parent.clone());
    assert_eq!(tool.name(), "team");
    assert!(tool.parallel_safe());

    let outcome = tool
        .call(
            json!({"tasks": [{"prompt": "alpha"}, {"prompt": "beta"}]}),
            &ToolContext::new(dir.path()),
        )
        .await
        .expect("team call");

    assert!(!outcome.is_error);
    assert!(
        outcome
            .content
            .contains("team: 2 task(s) - 2 completed, 0 failed, 0 cancelled"),
        "{}",
        outcome.content
    );
    assert!(outcome.content.contains("#1 completed"));
    assert!(outcome.content.contains("#2 completed"));
    assert!(outcome.content.contains("first"));
    assert!(outcome.content.contains("second"));

    // 六个效果，顺序需满足 fold 的期望：state、handoff、result。
    let kinds: Vec<&str> = outcome.effects.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "task.state",
            "task.handoff",
            "task.handoff.result",
            "task.state",
            "task.handoff",
            "task.handoff.result"
        ]
    );
    let handoff = &outcome.effects[1];
    assert_eq!(handoff.data["from"], json!(parent.session_id.as_str()));
    assert_eq!(handoff.data["to"], outcome.effects[0].data["task_id"]);

    // 父会话加两个子会话，都是真实落盘的日志。
    let files: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read dir")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    assert_eq!(files.len(), 3);
}

/// max_concurrency 生效：峰值并发受限，总耗时按批次增长。
#[tokio::test]
async fn team_tool_is_bounded_by_max_concurrency() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let slow = Arc::new(Slow::new(Duration::from_millis(120)));
    let host = host(dir.path(), slow.clone(), Registry::new());
    let tool = host.team_tool(parent.clone());

    let started = std::time::Instant::now();
    let outcome = tool
        .call(
            json!({
                "tasks": [
                    {"prompt": "one"},
                    {"prompt": "two"},
                    {"prompt": "three"},
                    {"prompt": "four"}
                ],
                "max_concurrency": 2
            }),
            &ToolContext::new(dir.path()),
        )
        .await
        .expect("team call");
    let elapsed = started.elapsed();

    assert!(!outcome.is_error);
    assert!(outcome.content.contains("4 completed"));
    assert!(slow.peak() <= 2, "peak concurrency was {}", slow.peak());
    assert!(
        elapsed >= Duration::from_millis(220),
        "two batches of 120ms cannot finish in {elapsed:?}"
    );
}

/// 取消父 turn 会及时停掉正在运行的子代理。
#[tokio::test]
async fn cancelling_the_parent_stops_running_children() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let host = host(
        dir.path(),
        Arc::new(Slow::new(Duration::from_secs(5))),
        Registry::new(),
    );
    let tool = host.team_tool(parent.clone());
    let cancel = Arc::new(AtomicBool::new(false));
    let ctx = ToolContext::with_cancel_flag(dir.path(), Arc::clone(&cancel));
    let started = std::time::Instant::now();

    let waiter = tokio::spawn(async move {
        tool.call(json!({"tasks": [{"prompt": "long"}]}), &ctx)
            .await
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    cancel.store(true, Ordering::SeqCst);
    let outcome = tokio::time::timeout(Duration::from_secs(3), waiter)
        .await
        .expect("cancellation must be prompt")
        .expect("join")
        .expect("tool call");

    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(outcome.content.contains("cancelled"), "{}", outcome.content);
}

/// 子代理继承父会话的沙箱。
#[tokio::test]
async fn children_inherit_the_parent_sandbox() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let mut tools = Registry::new();
    tools.register(Arc::new(Probe)).expect("register probe");
    let host = Arc::new(
        SubagentHost::new(
            Arc::new(Scripted::new(vec![
                tool_reply("probe", json!({})),
                reply("done"),
            ])),
            "scripted-1",
            tools,
            dir.path().to_path_buf(),
        )
        .with_sandbox(Arc::new(drust_sandbox::Unrestricted::new())),
    );

    let child = host
        .run(
            &parent,
            drust_team::SubagentSpec {
                prompt: "probe".to_string(),
                ..drust_team::SubagentSpec::default()
            },
        )
        .await
        .expect("run child");

    let result = child_tool_result(dir.path(), &child.session_id);
    assert_eq!(result.message.text(), "sandboxed");
}

/// 子代理继承父会话的审批策略（Deny 时被拒并记 approval_rejected）。
#[tokio::test]
async fn children_inherit_the_parent_approval_policy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let mut tools = Registry::new();
    tools.register(Arc::new(Gated)).expect("register gated");
    let host = Arc::new(
        SubagentHost::new(
            Arc::new(Scripted::new(vec![
                tool_reply("gated", json!({})),
                reply("done"),
            ])),
            "scripted-1",
            tools,
            dir.path().to_path_buf(),
        )
        .with_approval(ApprovalPolicy::Deny),
    );

    let child = host
        .run(
            &parent,
            drust_team::SubagentSpec {
                prompt: "gate".to_string(),
                ..drust_team::SubagentSpec::default()
            },
        )
        .await
        .expect("run child");

    let result = child_tool_result(dir.path(), &child.session_id);
    assert!(result.message.is_error);
    assert!(
        result.message.text().contains("approval denied by policy"),
        "{}",
        result.message.text()
    );
    assert_eq!(result.error_code.as_deref(), Some("approval_rejected"));
}
