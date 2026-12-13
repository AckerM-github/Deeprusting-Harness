//! 幂等键，以及 resume 如何处理 checkpoint 里记着的调用。
//!
//! 崩溃可能让一次工具调用停在三种形态。结果已落地且 checkpoint 也这么写：
//! resume 绝不能再跑它一次。结果已落地但 checkpoint 仍说 running：同样不能重跑，
//! 因为日志才是「发生过什么」的记录。什么都没落地：resume 必须补完它，而且必须
//! 沿用 checkpoint 携带的同一个键，让宿主能对副作用去重。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_agent::{idempotency_key, AgentLoop, ApprovalPolicy};
use drust_core::{CallId, Message, MessageSource, Part, RunId, SessionId, StepId, TraceId, TurnId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall};
use drust_session::{
    read_session, AssistantMessageData, Budgets, Empty, EventIds, EventKind, FinishReason,
    MessageData, Origin, RunCheckpointData, RunStartedData, RunStatus, SessionHeader,
    SessionWriter, ToolCallData, ToolCallRecord, ToolCallStatus, ToolResultData,
};
use drust_tools::{Registry, Tool, ToolContext, ToolError, ToolOutcome};

const TS: i64 = 1_700_000_000_000;
const ARGUMENTS: &str = "{\"n\":1}";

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

/// 统计运行次数，好让恢复后的回合证明自己没有重跑。
struct Counter {
    calls: AtomicUsize,
    guarded: bool,
}

impl Counter {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            guarded: false,
        }
    }

    fn guarded() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            guarded: true,
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Tool for Counter {
    fn name(&self) -> &str {
        "counter"
    }

    fn description(&self) -> &str {
        "count how often it runs"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"n": {"type": "integer"}}})
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        self.guarded
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutcome::ok("counted"))
    }
}

fn new_session(dir: &std::path::Path) -> SessionWriter {
    let header = SessionHeader::new(
        SessionId::new(),
        TS,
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

fn count(names: &[String], want: &str) -> usize {
    names.iter().filter(|name| name.as_str() == want).count()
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

/// 取唯一那次调用在最新 checkpoint 里的记录。
fn last_record(writer: &SessionWriter) -> ToolCallRecord {
    let dir = writer.path().parent().expect("session dir").to_path_buf();
    let loaded = read_session(&dir, writer.session_id().clone()).expect("read session");
    loaded
        .events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::RunCheckpoint(data) => data.tool_calls.first().cloned(),
            _ => None,
        })
        .expect("a checkpoint records the call")
}

/// 写一段「工具调用在途时进程死掉」的 run 前缀。
///
/// `state` 是最后一条 checkpoint 对这次调用的说法；`with_result` 决定日志里是否
/// 已有一条 `tool.result`。两者的组合对应两种崩溃窗口：结果已落地但 checkpoint
/// 落后，或者什么都没落地。`key` 是 checkpoint 记录的键：调用方决定用规范键，
/// 还是模拟一个在键出现之前写下的 checkpoint。
fn write_crashed_tool_step_with_key(
    writer: &mut SessionWriter,
    call_id: &CallId,
    state: ToolCallStatus,
    with_result: bool,
    key: Option<&str>,
) {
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
                message: Message::user("hi", TS, MessageSource::User),
            }),
        )
        .expect("user.message");
    writer
        .append(step.clone(), EventKind::StepStarted(Empty {}))
        .expect("step.started");
    writer
        .append(
            run.clone(),
            EventKind::RunCheckpoint(RunCheckpointData {
                last_seq: writer.last_seq(),
                status: RunStatus::Running,
                budgets: zero_budgets(),
                tool_calls: Vec::new(),
                approvals: Vec::new(),
                last_message_id: None,
            }),
        )
        .expect("checkpoint");

    let message = Message::assistant(
        vec![Part::ToolCall {
            id: call_id.to_string(),
            name: "counter".to_string(),
            arguments: ARGUMENTS.to_string(),
        }],
        TS + 1,
        MessageSource::Model {
            provider: "scripted".to_string(),
            model: "scripted-1".to_string(),
        },
    );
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
    writer
        .append(
            step.clone(),
            EventKind::ToolCall(ToolCallData {
                call_id: call_id.clone(),
                name: "counter".to_string(),
                arguments: ARGUMENTS.to_string(),
            }),
        )
        .expect("tool.call");

    writer
        .append(
            run,
            EventKind::RunCheckpoint(RunCheckpointData {
                last_seq: writer.last_seq(),
                status: RunStatus::Running,
                budgets: zero_budgets(),
                tool_calls: vec![ToolCallRecord {
                    call_id: call_id.clone(),
                    name: "counter".to_string(),
                    state,
                    idempotency_key: key.map(str::to_string),
                }],
                approvals: Vec::new(),
                last_message_id: Some(message_id),
            }),
        )
        .expect("checkpoint with the call");

    if with_result {
        writer
            .append(
                step,
                EventKind::ToolResult(ToolResultData {
                    call_id: call_id.clone(),
                    message: Message::tool_result(call_id.as_str(), "counted", false, TS + 2),
                    error_code: None,
                }),
            )
            .expect("tool.result");
    }
}

/// 用规范键写出崩溃前缀，并返回该键。
fn write_crashed_tool_step(
    writer: &mut SessionWriter,
    call_id: &CallId,
    state: ToolCallStatus,
    with_result: bool,
) -> String {
    let key = idempotency_key(writer.session_id().as_str(), call_id.as_str(), ARGUMENTS);
    write_crashed_tool_step_with_key(writer, call_id, state, with_result, Some(&key));
    key
}

/// 键稳定、带 idem: 前缀、64 位小写 hex，且会话/call/参数字节差异都会改变键。
#[test]
fn the_key_is_stable_and_separates_its_inputs() {
    let key = idempotency_key("ses_1", "call_1", ARGUMENTS);
    assert_eq!(key, idempotency_key("ses_1", "call_1", ARGUMENTS));
    assert!(key.starts_with("idem:"));
    let digest = key.strip_prefix("idem:").expect("prefix");
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "the digest must be lowercase hex: {digest}"
    );

    // 参数差一个字节就是另一次调用。
    assert_ne!(key, idempotency_key("ses_1", "call_1", "{\"n\":2}"));
    // 参数按原样参与哈希，不被重新序列化。
    assert_ne!(key, idempotency_key("ses_1", "call_1", "{ \"n\":1}"));
    // 换掉会话或 call id 中任何一个，键都必须改变。
    assert_ne!(key, idempotency_key("ses_2", "call_1", ARGUMENTS));
    assert_ne!(key, idempotency_key("ses_1", "call_2", ARGUMENTS));
}

/// 每次 checkpoint 记录的调用都带公式算出的键，同一调用从 pending 到 completed 键不变。
#[tokio::test]
async fn every_checkpointed_call_carries_the_key_the_formula_gives() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let counter = Arc::new(Counter::new());
    let mut tools = Registry::new();
    tools.register(counter.clone()).expect("register counter");
    let provider = Arc::new(Scripted::new(vec![
        reply(
            "",
            vec![ToolCall {
                id: "remote-1".to_string(),
                name: "counter".to_string(),
                arguments: ARGUMENTS.to_string(),
            }],
            FinishReason::ToolCalls,
        ),
        reply("done", vec![], FinishReason::Stop),
    ]));
    let agent = AgentLoop::new(provider, "scripted-1", tools);
    agent.run(&mut writer, "hi").await.expect("run");
    assert_eq!(counter.calls(), 1);

    let session_id = writer.session_id().clone();
    let session_dir = dir.path().to_path_buf();
    let loaded = read_session(&session_dir, session_id.clone()).expect("read session");
    let mut seen: Vec<(ToolCallStatus, String)> = Vec::new();
    for event in &loaded.events {
        let EventKind::RunCheckpoint(data) = &event.kind else {
            continue;
        };
        for record in &data.tool_calls {
            let key = record
                .idempotency_key
                .as_deref()
                .expect("every checkpointed call carries an idempotency key");
            assert_eq!(
                key,
                idempotency_key(session_id.as_str(), record.call_id.as_str(), ARGUMENTS)
            );
            seen.push((record.state, key.to_string()));
        }
    }
    assert!(
        seen.len() >= 2,
        "the pending checkpoint and the finished one both record the call, saw {seen:?}"
    );
    let first_key = seen.first().map(|(_, key)| key.clone()).expect("recorded");
    assert!(
        seen.iter().all(|(_, key)| *key == first_key),
        "one call, one key, from announcement to result: {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|(state, _)| *state == ToolCallStatus::Pending),
        "the call is checkpointed before it runs: {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|(state, _)| *state == ToolCallStatus::Completed),
        "the finished call is checkpointed with its result: {seen:?}"
    );
}

/// 结果已落地的调用不重跑，checkpoint 与日志已有结果对账为 completed。
#[tokio::test]
async fn resume_does_not_replay_a_call_whose_result_already_landed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let call_id = CallId::new();
    let session_id = {
        let mut writer = new_session(dir.path());
        let key = write_crashed_tool_step(&mut writer, &call_id, ToolCallStatus::Running, true);
        assert_eq!(
            key,
            idempotency_key(writer.session_id().as_str(), call_id.as_str(), ARGUMENTS)
        );
        writer.session_id().clone()
    };

    let mut writer = SessionWriter::open(dir.path(), session_id.clone()).expect("reopen");
    let before = event_names(&writer);
    let counter = Arc::new(Counter::new());
    let mut tools = Registry::new();
    tools.register(counter.clone()).expect("register counter");
    let provider = Arc::new(Scripted::new(vec![reply(
        "after the crash",
        vec![],
        FinishReason::Stop,
    )]));
    let agent = AgentLoop::new(provider, "scripted-1", tools);
    let result = agent.resume(&mut writer).await.expect("resume");
    assert_eq!(result.status, RunStatus::Completed);

    assert_eq!(counter.calls(), 0, "a landed result must not run again");
    let names = event_names(&writer);
    assert_eq!(
        count(&names, "tool.call"),
        count(&before, "tool.call"),
        "recovery must not announce the call again"
    );
    assert_eq!(
        count(&names, "tool.result"),
        1,
        "the recorded result stands"
    );

    let record = last_record(&writer);
    assert_eq!(record.call_id, call_id);
    assert_eq!(
        record.state,
        ToolCallStatus::Completed,
        "the checkpoint is reconciled with the result the log already holds"
    );
    let expected = idempotency_key(session_id.as_str(), call_id.as_str(), ARGUMENTS);
    assert_eq!(record.idempotency_key.as_deref(), Some(expected.as_str()));
}

/// 没落地结果的开放调用重跑恰好一次，沿用崩溃时留在 checkpoint 的键。
#[tokio::test]
async fn resume_reruns_a_call_that_never_recorded_a_result_under_the_same_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let call_id = CallId::new();
    let (session_id, key) = {
        let mut writer = new_session(dir.path());
        let key = write_crashed_tool_step(&mut writer, &call_id, ToolCallStatus::Running, false);
        (writer.session_id().clone(), key)
    };

    let mut writer = SessionWriter::open(dir.path(), session_id.clone()).expect("reopen");
    let before = event_names(&writer);
    let counter = Arc::new(Counter::new());
    let mut tools = Registry::new();
    tools.register(counter.clone()).expect("register counter");
    let provider = Arc::new(Scripted::new(vec![reply(
        "after the crash",
        vec![],
        FinishReason::Stop,
    )]));
    let agent = AgentLoop::new(provider, "scripted-1", tools);
    let result = agent.resume(&mut writer).await.expect("resume");
    assert_eq!(result.status, RunStatus::Completed);

    assert_eq!(counter.calls(), 1, "the open call is finished exactly once");
    assert_eq!(result.tool_calls, 1, "the retried call is accounted for");
    let names = event_names(&writer);
    assert_eq!(
        count(&names, "tool.call"),
        count(&before, "tool.call"),
        "a retry reuses the announcement already in the log, it does not re-announce"
    );
    assert_eq!(count(&names, "tool.result"), 1);

    let record = last_record(&writer);
    assert_eq!(record.state, ToolCallStatus::Completed);
    assert_eq!(
        record.idempotency_key.as_deref(),
        Some(key.as_str()),
        "the retry keeps the key the crash left in the checkpoint"
    );
    assert_eq!(
        key,
        idempotency_key(session_id.as_str(), call_id.as_str(), ARGUMENTS)
    );
}

/// 日志从未批准过的调用不会被 resume 绕过审批，保持未应答。
#[tokio::test]
async fn resume_does_not_bypass_an_approval_the_log_never_granted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let call_id = CallId::new();
    let session_id = {
        let mut writer = new_session(dir.path());
        let _ = write_crashed_tool_step(&mut writer, &call_id, ToolCallStatus::Pending, false);
        writer.session_id().clone()
    };

    let mut writer = SessionWriter::open(dir.path(), session_id).expect("reopen");
    let counter = Arc::new(Counter::guarded());
    let mut tools = Registry::new();
    tools.register(counter.clone()).expect("register counter");
    let provider = Arc::new(Scripted::new(vec![reply(
        "after the crash",
        vec![],
        FinishReason::Stop,
    )]));
    let agent = AgentLoop::new(provider, "scripted-1", tools).with_approval(ApprovalPolicy::Deny);
    agent.resume(&mut writer).await.expect("resume");

    assert_eq!(
        counter.calls(),
        0,
        "a policy that denies approval must not be bypassed by a resume"
    );
    assert_eq!(
        count(&event_names(&writer), "tool.result"),
        0,
        "the call stays unanswered; the fold hands the model a repair message"
    );
}

/// 旧 checkpoint 没有键时，resume 补上这次调用本应拥有的键。
#[tokio::test]
async fn resume_stamps_a_key_on_a_checkpoint_written_before_keys_existed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let call_id = CallId::new();
    let session_id = {
        let mut writer = new_session(dir.path());
        write_crashed_tool_step_with_key(
            &mut writer,
            &call_id,
            ToolCallStatus::Running,
            false,
            None,
        );
        writer.session_id().clone()
    };

    let mut writer = SessionWriter::open(dir.path(), session_id.clone()).expect("reopen");
    let counter = Arc::new(Counter::new());
    let mut tools = Registry::new();
    tools.register(counter.clone()).expect("register counter");
    let provider = Arc::new(Scripted::new(vec![reply(
        "after the crash",
        vec![],
        FinishReason::Stop,
    )]));
    let agent = AgentLoop::new(provider, "scripted-1", tools);
    agent.resume(&mut writer).await.expect("resume");

    assert_eq!(counter.calls(), 1, "the open call is still finished");
    let record = last_record(&writer);
    assert_eq!(record.state, ToolCallStatus::Completed);
    let expected = idempotency_key(session_id.as_str(), call_id.as_str(), ARGUMENTS);
    assert_eq!(
        record.idempotency_key.as_deref(),
        Some(expected.as_str()),
        "an old checkpoint gains the key this call would have had"
    );
}
