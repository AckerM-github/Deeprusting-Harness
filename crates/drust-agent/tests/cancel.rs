//! Cancelling a run that is still talking to the provider.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;

use drust_agent::AgentLoop;
use drust_core::{Message, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_session::{
    fold, read_session, AbortBy, EventKind, FinishReason, Origin, RunStatus, SessionHeader,
    SessionWriter, TurnReason,
};
use drust_tools::Registry;

/// A provider that says one thing, then stalls as if the model were slow.
struct Stalling {
    first_delta: Option<String>,
    /// When the fake provider is allowed to finish on its own.
    stall: Duration,
    calls: Mutex<u32>,
}

#[async_trait]
impl LlmProvider for Stalling {
    fn name(&self) -> &str {
        "stalling"
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        if let Ok(mut calls) = self.calls.lock() {
            *calls += 1;
        }
        if let Some(delta) = &self.first_delta {
            let _ = tx.send(LlmEvent::TextDelta(delta.clone())).await;
        }
        tokio::time::sleep(self.stall).await;
        Ok(ModelReply {
            text: "the model finished after all".to_string(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish_reason: FinishReason::Stop,
            usage: None,
        })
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

/// Flip the cancel flag once the run has had time to start streaming.
fn cancel_later(handle: Arc<std::sync::atomic::AtomicBool>, after: Duration) {
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        handle.store(true, Ordering::SeqCst);
    });
}

#[tokio::test]
async fn cancelling_mid_stream_keeps_the_text_that_arrived() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Stalling {
        first_delta: Some("partial answer".to_string()),
        stall: Duration::from_secs(30),
        calls: Mutex::new(0),
    });
    let agent = AgentLoop::new(provider, "scripted-1", Registry::new());
    cancel_later(agent.cancel_handle(), Duration::from_millis(300));

    let started = Instant::now();
    let result = agent.run(&mut writer, "hi").await.expect("run");
    let elapsed = started.elapsed();

    assert_eq!(result.status, RunStatus::Cancelled);
    assert!(matches!(
        result.reason,
        TurnReason::Aborted {
            by: AbortBy::User,
            ..
        }
    ));
    assert_eq!(result.final_text, "partial answer");
    // The stale 30s sleep must not be what ended the run.
    assert!(
        elapsed < Duration::from_secs(5),
        "the run waited {elapsed:?} for the provider"
    );

    let dir = writer.path().parent().expect("session dir").to_path_buf();
    let loaded = read_session(&dir, writer.session_id().clone()).expect("read session");
    let assistant: Vec<_> = loaded
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::AssistantMessage(data) => Some(data),
            _ => None,
        })
        .collect();
    assert_eq!(assistant.len(), 1, "a cancelled step writes one message");
    assert_eq!(assistant[0].message.text(), "partial answer");
    assert_eq!(assistant[0].finish_reason, FinishReason::Aborted);

    let finished = loaded
        .events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::RunFinished(data) => Some(data.status),
            _ => None,
        })
        .expect("run.finished");
    assert_eq!(finished, RunStatus::Cancelled);

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    assert_eq!(
        view.messages.iter().map(Message::text).collect::<Vec<_>>(),
        vec!["hi".to_string(), "partial answer".to_string()]
    );
}

#[tokio::test]
async fn cancelling_before_any_delta_writes_no_assistant_message() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Stalling {
        first_delta: None,
        stall: Duration::from_secs(30),
        calls: Mutex::new(0),
    });
    let agent = AgentLoop::new(provider, "scripted-1", Registry::new());
    cancel_later(agent.cancel_handle(), Duration::from_millis(300));

    let started = Instant::now();
    let result = agent.run(&mut writer, "hi").await.expect("run");
    let elapsed = started.elapsed();

    assert_eq!(result.status, RunStatus::Cancelled);
    assert!(
        elapsed < Duration::from_secs(5),
        "the run waited {elapsed:?} for the provider"
    );

    let dir = writer.path().parent().expect("session dir").to_path_buf();
    let loaded = read_session(&dir, writer.session_id().clone()).expect("read session");
    assert!(
        !loaded
            .events
            .iter()
            .any(|event| matches!(event.kind, EventKind::AssistantMessage(_))),
        "a step that produced nothing must not record a message"
    );
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    assert_eq!(
        view.messages.iter().map(Message::text).collect::<Vec<_>>(),
        vec!["hi".to_string()]
    );
}
