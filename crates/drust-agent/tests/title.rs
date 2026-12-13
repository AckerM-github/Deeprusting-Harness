//! 自动命名：`session.title` 事件是 run 尾部的一次尽力而为调用，失败也不影响 run。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use drust_agent::{AgentLoop, TitlePolicy};
use drust_core::{Message, MessageSource, RunId, SessionId, StepId, TraceId, TurnId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_session::event::TitleData;
use drust_session::{
    fold, read_session, Budgets, Empty, EventIds, EventKind, FinishReason, MessageData, Origin,
    RunCheckpointData, RunStartedData, RunStatus, SessionHeader, SessionWriter,
};
use drust_tools::Registry;

/// 脚本化 provider 一次调用要做的事。
enum ScriptedStep {
    /// 用这段文本作答。
    Reply(String),
    /// 让这次调用失败。
    Fail,
}

/// 按脚本作答、并统计调用次数的 provider。
struct Scripted {
    steps: Mutex<VecDeque<ScriptedStep>>,
    calls: AtomicUsize,
}

impl Scripted {
    fn new(steps: Vec<ScriptedStep>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        let step = self
            .steps
            .lock()
            .map_err(|_| LlmError::Protocol("scripted provider poisoned".into()))?
            .pop_front()
            .ok_or_else(|| LlmError::Protocol("no scripted step left".into()))?;
        match step {
            ScriptedStep::Reply(text) => {
                let reply = reply(&text);
                let _ = tx.send(LlmEvent::TextDelta(reply.text.clone())).await;
                Ok(reply)
            }
            ScriptedStep::Fail => Err(LlmError::Protocol("scripted failure".into())),
        }
    }
}

fn reply(text: &str) -> ModelReply {
    ModelReply {
        text: text.to_string(),
        reasoning: String::new(),
        tool_calls: Vec::new(),
        finish_reason: FinishReason::Stop,
        usage: Some(drust_llm::Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

fn reply_step(text: &str) -> ScriptedStep {
    ScriptedStep::Reply(text.to_string())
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

fn title_events(writer: &SessionWriter) -> Vec<TitleData> {
    let dir = writer.path().parent().expect("session dir").to_path_buf();
    let loaded = read_session(&dir, writer.session_id().clone()).expect("read session");
    loaded
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::SessionTitle(data) => Some(data.clone()),
            _ => None,
        })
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

/// 写一段「第一次模型回复还没落地就死掉」的 run 前缀。
fn write_crashed_prefix(writer: &mut SessionWriter) {
    let ts = 1_700_000_000_000;
    let run_id = RunId::new();
    let turn_id = TurnId::new();
    let step_id = StepId::new();
    let trace_id = TraceId::new();
    let run = EventIds::run(run_id.clone(), trace_id.clone());
    let turn = EventIds::turn(run_id.clone(), turn_id.clone(), trace_id.clone());
    let step = EventIds::step(run_id.clone(), turn_id.clone(), step_id.clone(), trace_id);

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
        .append(step, EventKind::StepStarted(Empty {}))
        .expect("step.started");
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
                last_message_id: None,
            }),
        )
        .expect("checkpoint");
}

/// 新 run 在结束后命名：恰好一次 session.title、是最后一条事件，折叠后 state.title 到位。
#[tokio::test]
async fn a_new_run_names_the_session_after_it_finishes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Scripted::new(vec![
        reply_step("working"),
        reply_step("\"Fix the build.\""),
    ]));
    let agent = AgentLoop::new(provider.clone(), "scripted-1", Registry::new())
        .with_auto_title(TitlePolicy::default());

    let result = agent
        .run(&mut writer, "make the build green")
        .await
        .expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.final_text, "working");
    assert_eq!(provider.calls(), 2, "one step call plus one title call");

    let names = event_names(&writer);
    assert_eq!(
        names.iter().filter(|name| *name == "session.title").count(),
        1
    );
    assert_eq!(names.last().map(String::as_str), Some("session.title"));

    let titles = title_events(&writer);
    assert_eq!(titles.len(), 1);
    assert_eq!(titles[0].title, "Fix the build");
    assert_eq!(titles[0].source, "model");

    let session_dir = writer.path().parent().expect("session dir").to_path_buf();
    let loaded = read_session(&session_dir, writer.session_id().clone()).expect("read session");
    for (index, event) in loaded.events.iter().enumerate() {
        assert_eq!(event.seq, index as u64 + 1, "seq must have no holes");
    }
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    assert_eq!(view.state.title.as_deref(), Some("Fix the build"));
}

/// 自动命名默认关闭：只调用一次模型，不产生 session.title。
#[tokio::test]
async fn auto_title_is_off_by_default() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Scripted::new(vec![reply_step("hello")]));
    let agent = AgentLoop::new(provider.clone(), "scripted-1", Registry::new());

    let result = agent.run(&mut writer, "hi").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(provider.calls(), 1, "naming must be off by default");
    assert!(title_events(&writer).is_empty());
    assert!(!event_names(&writer).contains(&"session.title".to_string()));
}

/// 已有标题永不覆盖：不再为标题多花一次模型调用，标题保持手写值。
#[tokio::test]
async fn an_existing_title_is_never_replaced() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    writer
        .append(
            EventIds::default(),
            EventKind::SessionTitle(TitleData {
                title: "manual".to_string(),
                source: "user".to_string(),
            }),
        )
        .expect("append title");

    let provider = Arc::new(Scripted::new(vec![reply_step("hi")]));
    let agent = AgentLoop::new(provider.clone(), "scripted-1", Registry::new())
        .with_auto_title(TitlePolicy::default());
    agent.run(&mut writer, "hello").await.expect("run");

    assert_eq!(
        provider.calls(),
        1,
        "a titled session must not spend a call on a new title"
    );
    let titles = title_events(&writer);
    assert_eq!(titles.len(), 1);
    assert_eq!(titles[0].title, "manual");
}

/// 标题调用失败不拖垮 run：run 仍 Completed，无 session.title，最后事件是 run.finished。
#[tokio::test]
async fn a_failed_title_call_does_not_fail_the_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Scripted::new(vec![
        reply_step("working"),
        ScriptedStep::Fail,
    ]));
    let agent = AgentLoop::new(provider.clone(), "scripted-1", Registry::new())
        .with_auto_title(TitlePolicy::default());

    let result = agent
        .run(&mut writer, "hi")
        .await
        .expect("run must survive");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.final_text, "working");
    assert_eq!(provider.calls(), 2);
    assert!(title_events(&writer).is_empty());

    let names = event_names(&writer);
    assert!(!names.contains(&"session.title".to_string()));
    assert_eq!(names.last().map(String::as_str), Some("run.finished"));
}

/// resume 从不命名会话：不额外花一次调用，只统计到一次 run.finished。
#[tokio::test]
async fn resume_never_names_the_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    write_crashed_prefix(&mut writer);
    let session_id = writer.session_id().clone();
    drop(writer);

    let mut writer = SessionWriter::open(dir.path(), session_id).expect("reopen");
    let provider = Arc::new(Scripted::new(vec![reply_step("resumed")]));
    let agent = AgentLoop::new(provider.clone(), "scripted-1", Registry::new())
        .with_auto_title(TitlePolicy::default());

    let result = agent.resume(&mut writer).await.expect("resume");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(
        provider.calls(),
        1,
        "resuming must not spend a call on a title"
    );
    assert!(title_events(&writer).is_empty());
    assert_eq!(
        event_names(&writer)
            .iter()
            .filter(|name| *name == "run.finished")
            .count(),
        1
    );
}
