//! What the loop does with `ask_user_question`: it asks, records both halves,
//! and never executes the tool.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_agent::{AgentLoop, QuestionAnswer, QuestionAsker, QuestionRequest, RunResult};
use drust_core::SessionId;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall};
use drust_session::{
    fold, read_session, Event, EventKind, FinishReason, LoadedSession, Origin, RunStatus,
    SessionHeader, SessionWriter, ToolResultData,
};
use drust_tools::{Registry, Tool, ToolContext, ToolError, ToolOutcome};

struct Scripted {
    replies: Mutex<VecDeque<ModelReply>>,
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
        usage: None,
    }
}

fn ask_reply(arguments: &str) -> ModelReply {
    reply(
        "",
        vec![ToolCall {
            id: "remote-1".to_string(),
            name: "ask_user_question".to_string(),
            arguments: arguments.to_string(),
        }],
        FinishReason::ToolCalls,
    )
}

fn done_reply() -> ModelReply {
    reply("done", vec![], FinishReason::Stop)
}

/// Stands in for the real tool: the loop must answer for it, never call it.
struct AskTool;

#[async_trait]
impl Tool for AskTool {
    fn name(&self) -> &str {
        "ask_user_question"
    }

    fn description(&self) -> &str {
        "asks the user a question"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"question": {"type": "string"}}})
    }

    fn asks_user(&self) -> bool {
        true
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        panic!("the loop must not execute ask_user_question");
    }
}

struct Fixed(QuestionAnswer);

#[async_trait]
impl QuestionAsker for Fixed {
    async fn ask(&self, _request: &QuestionRequest) -> QuestionAnswer {
        self.0.clone()
    }
}

fn registry() -> Registry {
    let mut tools = Registry::new();
    tools.register(Arc::new(AskTool)).expect("register");
    tools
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

fn names(events: &[Event]) -> Vec<&str> {
    events.iter().map(|event| event.name()).collect()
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

async fn run_once(
    asker: Option<QuestionAnswer>,
    arguments: &str,
) -> (tempfile::TempDir, SessionWriter, RunResult) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Scripted {
        replies: Mutex::new(vec![ask_reply(arguments), done_reply()].into()),
    });
    let mut agent = AgentLoop::new(provider, "scripted-1", registry());
    if let Some(answer) = asker {
        agent = agent.with_question_asker(Arc::new(Fixed(answer)));
    }
    let result = agent.run(&mut writer, "ask me").await.expect("run");
    (dir, writer, result)
}

#[tokio::test]
async fn an_answered_question_lands_as_its_tool_result() {
    let (_dir, writer, result) = run_once(
        Some(QuestionAnswer::Answered("blue".to_string())),
        r#"{"question":"favourite colour?","options":["red","blue"],"allow_custom":true}"#,
    )
    .await;
    assert_eq!(result.status, RunStatus::Completed);

    let loaded = load(&writer);
    let names = names(&loaded.events);
    let call = names
        .iter()
        .position(|name| *name == "tool.call")
        .expect("call");
    let asked = names
        .iter()
        .position(|name| *name == "question.requested")
        .expect("question.requested");
    let answered = names
        .iter()
        .position(|name| *name == "question.answered")
        .expect("question.answered");
    let tool_result = names
        .iter()
        .position(|name| *name == "tool.result")
        .expect("tool.result");
    assert!(call < asked && asked < answered && answered < tool_result);

    let results = results(&loaded.events);
    assert_eq!(results.len(), 1);
    assert!(!results[0].message.is_error);
    assert_eq!(results[0].message.text(), "blue");
    assert!(results[0].error_code.is_none());

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "fold issues: {:?}", view.issues);
    assert!(view.state.pending_questions.is_empty());
}

#[tokio::test]
async fn a_dismissed_question_is_a_failed_result() {
    let (_dir, writer, result) = run_once(
        Some(QuestionAnswer::Dismissed),
        r#"{"question":"continue?"}"#,
    )
    .await;
    assert_eq!(result.status, RunStatus::Completed);

    let loaded = load(&writer);
    let results = results(&loaded.events);
    assert_eq!(results.len(), 1);
    assert!(results[0].message.is_error);
    assert_eq!(results[0].error_code.as_deref(), Some("question_dismissed"));
    assert_eq!(
        results[0].message.text(),
        "the user dismissed the question without answering"
    );

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty());
    assert!(view.state.pending_questions.is_empty());
}

#[tokio::test]
async fn without_an_asker_the_question_fails_closed() {
    let (_dir, writer, _) = run_once(None, r#"{"question":"anyone there?"}"#).await;
    let loaded = load(&writer);
    let results = results(&loaded.events);
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0].error_code.as_deref(),
        Some("question_unavailable")
    );
    // The question was still recorded, so the log shows what the model wanted.
    assert!(names(&loaded.events).contains(&"question.answered"));
}

#[tokio::test]
async fn an_empty_question_is_rejected_before_asking() {
    let (_dir, writer, result) = run_once(
        Some(QuestionAnswer::Answered("ignored".to_string())),
        r#"{"question":"   "}"#,
    )
    .await;
    assert_eq!(result.status, RunStatus::Completed);

    let loaded = load(&writer);
    let names = names(&loaded.events);
    assert!(!names.contains(&"question.requested"));
    assert!(!names.contains(&"question.answered"));
    let results = results(&loaded.events);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].error_code.as_deref(), Some("invalid_arguments"));
}
