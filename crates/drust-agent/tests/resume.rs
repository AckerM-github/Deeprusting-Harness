//! 恢复崩溃的 run：日志是唯一状态，因此恢复只是一次读取。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use drust_agent::{AgentError, AgentLoop, EventBus, ToolCallEvent, ToolCallHandler, Verdict};
use drust_core::{CallId, Message, MessageSource, Part, RunId, SessionId, StepId, TraceId, TurnId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_session::{
    fold, read_session, AssistantMessageData, Budgets, Empty, EventIds, EventKind, FinishReason,
    MessageData, Origin, RunCheckpointData, RunStartedData, RunStatus, SessionHeader,
    SessionWriter, ToolCallData, ToolCallRecord, ToolCallStatus,
};
use drust_tools::Registry;

/// 逐条吐出预设回复的 provider。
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

fn reply(text: &str) -> ModelReply {
    ModelReply {
        text: text.to_string(),
        reasoning: String::new(),
        tool_calls: Vec::new(),
        finish_reason: FinishReason::Stop,
        usage: Some(drust_llm::Usage {
            input_tokens: 7,
            output_tokens: 3,
        }),
    }
}

fn new_session(dir: &std::path::Path, ts: i64) -> SessionWriter {
    let header = SessionHeader::new(
        SessionId::new(),
        ts,
        dir.display().to_string(),
        "standard",
        Origin::User,
    );
    SessionWriter::create(dir, header).expect("create session")
}

fn event_names(writer: &SessionWriter) -> Vec<String> {
    let dir = writer.path().parent().expect("session dir").to_path_buf();
    let loaded = read_session(&dir, writer.session_id().clone()).expect("read session");
    loaded
        .events
        .iter()
        .map(|event| event.kind.name().to_string())
        .collect()
}

fn zero_budgets() -> Budgets {
    Budgets {
        input_tokens: 0,
        output_tokens: 0,
        cost_usd: 0.0,
        tool_calls: 0,
        wall_ms: 0,
    }
}

/// 写一段「第一次模型调用后就死掉」的 run 前缀。
///
/// `assistant` 给 Some 时额外落一条 assistant 消息与紧跟其后的 checkpoint。
fn write_crashed_prefix(writer: &mut SessionWriter, assistant: Option<Message>) -> (RunId, TurnId) {
    let ts = 1_700_000_000_000;
    let run_id = RunId::new();
    let turn_id = TurnId::new();
    let step_id = StepId::new();
    let trace_id = TraceId::new();
    let run = EventIds::run(run_id.clone(), trace_id.clone());
    let turn = EventIds::turn(run_id.clone(), turn_id.clone(), trace_id.clone());
    let step = EventIds::step(
        run_id.clone(),
        turn_id.clone(),
        step_id.clone(),
        trace_id.clone(),
    );

    writer
        .append(
            run.clone(),
            EventKind::RunStarted(RunStartedData {
                provider: "scripted".to_string(),
                model: "scripted-1".to_string(),
            }),
        )
        .expect("run.started");
    writer
        .append(turn, EventKind::TurnStarted(Empty {}))
        .expect("turn.started");
    writer
        .append(
            step.clone(),
            EventKind::UserMessage(MessageData {
                message: Message::user("hi", ts, MessageSource::User),
            }),
        )
        .expect("user.message");
    writer
        .append(step.clone(), EventKind::StepStarted(Empty {}))
        .expect("step.started");
    let last_seq = writer.last_seq();
    writer
        .append(
            run.clone(),
            EventKind::RunCheckpoint(RunCheckpointData {
                last_seq,
                status: RunStatus::Running,
                budgets: zero_budgets(),
                tool_calls: Vec::new(),
                approvals: Vec::new(),
                last_message_id: None,
            }),
        )
        .expect("checkpoint");
    if let Some(message) = assistant {
        let message_id = message.id.clone();
        writer
            .append(
                step.clone(),
                EventKind::AssistantMessage(AssistantMessageData {
                    message,
                    finish_reason: FinishReason::ToolCalls,
                }),
            )
            .expect("assistant.message");
        let last_seq = writer.last_seq();
        writer
            .append(
                run,
                EventKind::RunCheckpoint(RunCheckpointData {
                    last_seq,
                    status: RunStatus::Running,
                    budgets: zero_budgets(),
                    tool_calls: Vec::new(),
                    approvals: Vec::new(),
                    last_message_id: Some(message_id),
                }),
            )
            .expect("checkpoint");
    }
    (run_id, turn_id)
}

/// 恢复开放的 run：不重写历史（run/turn/user 各一条），seq 无空洞，折叠后是原历史加新回复。
#[tokio::test]
async fn resume_continues_an_open_run_without_rewriting_history() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session_id = {
        let mut writer = new_session(dir.path(), 1_700_000_000_000);
        let (run_id, _turn_id) = write_crashed_prefix(&mut writer, None);
        let session_id = writer.session_id().clone();
        drop(writer);

        let mut writer = SessionWriter::open(dir.path(), session_id.clone()).expect("reopen");
        let provider = Arc::new(Scripted::new(vec![reply("resumed")]));
        let agent = AgentLoop::new(provider, "scripted-1", Registry::new());
        let result = agent.resume(&mut writer).await.expect("resume");

        assert_eq!(result.status, RunStatus::Completed);
        assert_eq!(result.final_text, "resumed");
        assert_eq!(result.run_id.to_string(), run_id.to_string());

        let names = event_names(&writer);
        assert_eq!(names.iter().filter(|n| *n == "run.started").count(), 1);
        assert_eq!(names.iter().filter(|n| *n == "turn.started").count(), 1);
        assert_eq!(names.iter().filter(|n| *n == "user.message").count(), 1);
        assert_eq!(names.iter().filter(|n| *n == "run.finished").count(), 1);
        assert_eq!(names.last().map(String::as_str), Some("run.finished"));
        session_id
    };

    let loaded = read_session(dir.path(), session_id).expect("read session");
    for (index, event) in loaded.events.iter().enumerate() {
        assert_eq!(event.seq, index as u64 + 1, "seq must have no holes");
    }
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    let texts: Vec<String> = view.messages.iter().map(|m| m.text()).collect();
    assert_eq!(texts, vec!["hi".to_string(), "resumed".to_string()]);
}

/// run 已结束时拒绝 resume（NothingToResume），且一个事件都不写。
#[tokio::test]
async fn resume_refuses_a_session_whose_run_already_finished() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path(), 1_700_000_000_000);
    let provider = Arc::new(Scripted::new(vec![reply("done")]));
    let agent = AgentLoop::new(provider, "scripted-1", Registry::new());
    agent.run(&mut writer, "hi").await.expect("run");
    let before = writer.last_seq();

    let provider = Arc::new(Scripted::new(vec![]));
    let agent = AgentLoop::new(provider, "scripted-1", Registry::new());
    let err = agent.resume(&mut writer).await.expect_err("must refuse");
    assert!(matches!(err, AgentError::NothingToResume));
    assert_eq!(writer.last_seq(), before, "a refused resume writes nothing");
}

/// 恢复不重跑未应答的工具调用：不新增 tool.call/tool.result，折叠为修复消息。
#[tokio::test]
async fn resume_does_not_rerun_an_unanswered_tool_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path(), 1_700_000_000_000);

    // 某步调用工具后、还没记录结果就死掉了。
    let call_id = CallId::new();
    let message = Message::assistant(
        vec![
            Part::Text {
                text: "working".to_string(),
            },
            Part::ToolCall {
                id: call_id.to_string(),
                name: "echo".to_string(),
                arguments: "{\"text\":\"pong\"}".to_string(),
            },
        ],
        1_700_000_000_001,
        MessageSource::Model {
            provider: "scripted".to_string(),
            model: "scripted-1".to_string(),
        },
    );
    let (run_id, turn_id) = write_crashed_prefix(&mut writer, Some(message));
    let step_id = StepId::new();
    let trace_id = TraceId::new();
    writer
        .append(
            EventIds::step(run_id.clone(), turn_id.clone(), step_id.clone(), trace_id),
            EventKind::ToolCall(ToolCallData {
                call_id: call_id.clone(),
                name: "echo".to_string(),
                arguments: "{\"text\":\"pong\"}".to_string(),
            }),
        )
        .expect("tool.call");
    let session_id = writer.session_id().clone();
    let calls_before = event_names(&writer)
        .iter()
        .filter(|name| *name == "tool.call")
        .count();
    drop(writer);

    let mut writer = SessionWriter::open(dir.path(), session_id.clone()).expect("reopen");
    let provider = Arc::new(Scripted::new(vec![reply("after the crash")]));
    let agent = AgentLoop::new(provider, "scripted-1", Registry::new());
    let result = agent.resume(&mut writer).await.expect("resume");
    assert_eq!(result.status, RunStatus::Completed);

    let names = event_names(&writer);
    assert_eq!(
        names.iter().filter(|name| *name == "tool.call").count(),
        calls_before,
        "recovery must not replay the call"
    );
    assert_eq!(
        names.iter().filter(|name| *name == "tool.result").count(),
        0
    );

    let loaded = read_session(dir.path(), session_id).expect("read session");
    let view = fold(&loaded.header, &loaded.events);
    let repair = view
        .messages
        .iter()
        .find(|message| matches!(message.source, MessageSource::Repair { .. }))
        .expect("fold derives a repair message for the missing result");
    assert!(repair.is_error);
    assert!(
        repair.text().contains("never recorded"),
        "{}",
        repair.text()
    );
    assert_eq!(
        repair.tool_call_id.as_deref(),
        Some(call_id.to_string().as_str())
    );
}

/// 否决所有调用的总线，用固定原因。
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

/// 恢复路径同样要过事件总线：崩溃后重启再否决，调用得到失败结果与 hook.denied，
/// 不会被重放执行，run 继续跑到结束。
#[tokio::test]
async fn resume_vetoes_an_orphaned_call_and_records_the_denial() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path(), 1_700_000_000_000);

    // 模型宣告了一次工具调用，之后进程就死了，结果没落地。
    let call_id = CallId::new();
    let message = Message::assistant(
        vec![Part::ToolCall {
            id: call_id.to_string(),
            name: "echo".to_string(),
            arguments: "{\"text\":\"pong\"}".to_string(),
        }],
        1_700_000_000_001,
        MessageSource::Model {
            provider: "scripted".to_string(),
            model: "scripted-1".to_string(),
        },
    );
    let (run_id, turn_id) = write_crashed_prefix(&mut writer, Some(message));
    // 真实崩溃点：checkpoint 已把调用记成 pending、tool.call 已宣告，但结果没落地。
    let last_seq = writer.last_seq();
    writer
        .append(
            EventIds::run(run_id.clone(), TraceId::new()),
            EventKind::RunCheckpoint(RunCheckpointData {
                last_seq,
                status: RunStatus::Running,
                budgets: zero_budgets(),
                tool_calls: vec![ToolCallRecord {
                    call_id: call_id.clone(),
                    name: "echo".to_string(),
                    state: ToolCallStatus::Pending,
                    idempotency_key: Some("resume-veto".to_string()),
                }],
                approvals: Vec::new(),
                last_message_id: None,
            }),
        )
        .expect("checkpoint with the running call");
    let step_id = StepId::new();
    let trace_id = TraceId::new();
    writer
        .append(
            EventIds::step(run_id, turn_id, step_id, trace_id),
            EventKind::ToolCall(ToolCallData {
                call_id: call_id.clone(),
                name: "echo".to_string(),
                arguments: "{\"text\":\"pong\"}".to_string(),
            }),
        )
        .expect("tool.call");
    let session_id = writer.session_id().clone();
    drop(writer);

    // 重启后总线按策略否决这次恢复的调用。
    let mut writer = SessionWriter::open(dir.path(), session_id.clone()).expect("reopen");
    let provider = Arc::new(Scripted::new(vec![reply("after the veto")]));
    let bus = EventBus::new().with_tool_call(Arc::new(DenyAllCalls::new("policy says no")));
    let agent =
        AgentLoop::new(provider, "scripted-1", Registry::new()).with_event_bus(Arc::new(bus));
    let result = agent.resume(&mut writer).await.expect("resume");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.final_text, "after the veto");

    let names = event_names(&writer);
    assert_eq!(
        names.iter().filter(|name| *name == "hook.denied").count(),
        1,
        "the veto must be recorded as an audit event"
    );
    assert_eq!(
        names.iter().filter(|name| *name == "tool.result").count(),
        1,
        "a vetoed recovery still answers the call"
    );
    assert_eq!(
        names.iter().filter(|name| *name == "tool.call").count(),
        1,
        "recovery must not replay the call"
    );

    let loaded = read_session(dir.path(), session_id).expect("read session");
    let denial = loaded
        .events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::HookDenied(data) => Some(data),
            _ => None,
        })
        .expect("hook.denied");
    assert_eq!(denial.hook, "policy");
    assert_eq!(denial.call, call_id);
    assert_eq!(denial.tool, "echo");
    assert_eq!(denial.reason, "policy says no");

    let reported = loaded
        .events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolResult(data) => Some(data),
            _ => None,
        })
        .expect("tool.result");
    assert_eq!(reported.call_id, call_id);
    assert_eq!(reported.error_code.as_deref(), Some("hook_denied"));
    assert!(reported.message.is_error);
    assert!(reported
        .message
        .text()
        .contains("denied by hook: policy says no"));

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    assert!(
        !view
            .messages
            .iter()
            .any(|message| matches!(message.source, MessageSource::Repair { .. })),
        "the veto answer must pair with the declared call"
    );
}
