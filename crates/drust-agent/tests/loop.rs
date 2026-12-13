//! 针对脚本化 provider 的端到端循环测试，全程不联网。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_agent::{AgentLoop, BudgetLimits};
use drust_core::{CallId, Message, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall};
use drust_session::{
    fold, read_session, FinishReason, Origin, RunStatus, SessionHeader, SessionWriter,
};
use drust_tools::{Registry, Tool, ToolContext, ToolError, ToolOutcome};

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

/// 把 text 参数原样返回的工具。
struct Echo;

#[async_trait]
impl Tool for Echo {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "echo the text argument"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"text": {"type": "string"}}})
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("text is required".into()))?;
        Ok(ToolOutcome::ok(text))
    }
}

fn new_session(dir: &std::path::Path) -> SessionWriter {
    let header = SessionHeader::new(
        SessionId::new(),
        1_700_000_000_000,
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

/// 纯文本一轮：事件顺序固定，折叠后得到 user + assistant 两条消息且无 issue。
#[tokio::test]
async fn plain_turn_records_the_expected_sequence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Scripted::new(vec![reply(
        "hello there",
        vec![],
        FinishReason::Stop,
    )]));
    let agent = AgentLoop::new(provider, "scripted-1", Registry::new());

    let result = agent.run(&mut writer, "hi").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.final_text, "hello there");
    assert_eq!(result.steps, 1);
    assert_eq!(result.usage.input_tokens, 10);

    let names = event_names(&writer);
    assert_eq!(
        names,
        vec![
            "run.started",
            "turn.started",
            "user.message",
            "step.started",
            "run.checkpoint",
            "assistant.message",
            "step.ended",
            "turn.ended",
            "run.checkpoint",
            "run.finished",
        ]
    );

    let dir = writer.path().parent().expect("session dir").to_path_buf();
    let loaded = read_session(&dir, writer.session_id().clone()).expect("read session");
    let view = fold(&loaded.header, &loaded.events);
    assert_eq!(view.messages.len(), 2);
    assert_eq!(view.messages[0].text(), "hi");
    assert_eq!(view.messages[1].text(), "hello there");
    assert!(view.issues.is_empty());
}

/// 带工具的一轮：tool.call/tool.result 往返落日志，折叠出 user/assistant/tool/assistant。
#[tokio::test]
async fn tool_turn_round_trips_through_the_log() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let first = reply(
        "",
        vec![ToolCall {
            id: "remote-1".to_string(),
            name: "echo".to_string(),
            arguments: "{\"text\":\"pong\"}".to_string(),
        }],
        FinishReason::ToolCalls,
    );
    let second = reply("done", vec![], FinishReason::Stop);
    let provider = Arc::new(Scripted::new(vec![first, second]));
    let mut tools = Registry::new();
    tools.register(Arc::new(Echo)).expect("register echo");

    let agent = AgentLoop::new(provider, "scripted-1", tools);
    let result = agent.run(&mut writer, "ping").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.tool_calls, 1);
    assert_eq!(result.steps, 2);
    assert_eq!(result.final_text, "done");

    let names = event_names(&writer);
    assert!(names.contains(&"tool.call".to_string()));
    assert!(names.contains(&"tool.result".to_string()));

    let dir = writer.path().parent().expect("session dir").to_path_buf();
    let loaded = read_session(&dir, writer.session_id().clone()).expect("read session");
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty());
    let roles: Vec<&str> = view.messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, vec!["user", "assistant", "tool", "assistant"]);
    let tool_message = &view.messages[2];
    assert_eq!(tool_message.text(), "pong");
    assert!(!tool_message.is_error);
    assert!(matches!(
        tool_message.source,
        drust_core::MessageSource::Tool { .. }
    ));

    // 记录的每个 call id 都是合法本地 id，而不是 provider 给的那个。
    let assistant_call = view.messages[1]
        .tool_calls()
        .next()
        .expect("assistant carried a call");
    assert_ne!(assistant_call.0, "remote-1");
    CallId::parse(assistant_call.0).expect("call id round-trips");
}

/// 步数预算耗尽时 run 判失败（MaxSteps），日志折叠无 issue 且 last_seq 对齐。
#[tokio::test]
async fn step_budget_stops_the_run_without_losing_the_log() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Scripted::new(vec![
        reply(
            "one",
            vec![ToolCall {
                id: "remote-1".to_string(),
                name: "echo".to_string(),
                arguments: "{\"text\":\"a\"}".to_string(),
            }],
            FinishReason::ToolCalls,
        ),
        reply(
            "two",
            vec![ToolCall {
                id: "remote-2".to_string(),
                name: "echo".to_string(),
                arguments: "{\"text\":\"b\"}".to_string(),
            }],
            FinishReason::ToolCalls,
        ),
    ]));
    let mut tools = Registry::new();
    tools.register(Arc::new(Echo)).expect("register echo");
    let agent = AgentLoop::new(provider, "scripted-1", tools).with_limits(BudgetLimits {
        max_steps: Some(1),
        ..BudgetLimits::default()
    });

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Failed);
    assert!(matches!(
        result.reason,
        drust_session::TurnReason::MaxSteps { limit: 1 }
    ));

    let dir = writer.path().parent().expect("session dir").to_path_buf();
    let loaded = read_session(&dir, writer.session_id().clone()).expect("read session");
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty());
    assert_eq!(view.last_seq, loaded.events.len() as u64);
}

/// 空白 prompt 在任何事件落盘之前就被拒绝。
#[tokio::test]
async fn empty_prompt_is_rejected_before_anything_is_written() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Scripted::new(vec![]));
    let agent = AgentLoop::new(provider, "scripted-1", Registry::new());
    let err = agent.run(&mut writer, "   ").await.expect_err("must fail");
    assert!(matches!(err, drust_agent::AgentError::EmptyPrompt));
    assert!(event_names(&writer).is_empty());
    let _ = Message::user("x", 0, drust_core::MessageSource::User);
}
