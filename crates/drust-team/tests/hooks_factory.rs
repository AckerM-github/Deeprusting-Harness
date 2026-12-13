//! Hooks factories: every child session gets its own hook sink.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use drust_agent::RunHooks;
use drust_core::{now_ms, RunId, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_session::{FinishReason, Origin, RunStatus, SessionHeader, SessionWriter};
use drust_team::{run_all, HooksFactory, ParentInfo, SubagentHost, SubagentSpec};
use drust_tools::Registry;

/// A provider that hands out pre-written replies in order.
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
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

/// Records lifecycle callbacks, tagged with the session the hooks were made
/// for, into one shared log.
struct RecordingHooks {
    session: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl RunHooks for RecordingHooks {
    fn run_started(&self, _run: &RunId) {
        self.log
            .lock()
            .expect("hooks log")
            .push(format!("started:{}", self.session));
    }

    fn run_finished(&self, _status: RunStatus, _text: &str) {
        self.log
            .lock()
            .expect("hooks log")
            .push(format!("finished:{}", self.session));
    }
}

/// A factory that records every session id it is asked for and returns a
/// fresh recording sink for that session.
fn recording_factory(
    calls: Arc<Mutex<Vec<SessionId>>>,
    log: Arc<Mutex<Vec<String>>>,
) -> HooksFactory {
    Arc::new(move |session: &SessionId| -> Arc<dyn RunHooks> {
        calls
            .lock()
            .expect("factory call log")
            .push(session.clone());
        Arc::new(RecordingHooks {
            session: session.as_str().to_string(),
            log: Arc::clone(&log),
        })
    })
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

fn new_host(dir: &Path, replies: Vec<ModelReply>) -> SubagentHost {
    SubagentHost::new(
        Arc::new(Scripted::new(replies)),
        "scripted-1",
        Registry::new(),
        dir.to_path_buf(),
    )
}

fn spec(prompt: &str) -> SubagentSpec {
    SubagentSpec {
        prompt: prompt.to_string(),
        ..SubagentSpec::default()
    }
}

#[tokio::test]
async fn factory_is_called_once_per_child_with_the_child_session_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let host = Arc::new(
        new_host(dir.path(), vec![reply("alpha"), reply("beta")])
            .with_hooks_factory(recording_factory(Arc::clone(&calls), Arc::clone(&log))),
    );

    let results = run_all(&host, &parent, vec![spec("first"), spec("second")]).await;
    let outcomes: Vec<_> = results
        .into_iter()
        .map(|result| result.expect("both children run"))
        .collect();
    assert_eq!(outcomes.len(), 2);

    let mut child_ids: Vec<String> = outcomes
        .iter()
        .map(|outcome| outcome.session_id.as_str().to_string())
        .collect();
    child_ids.sort();
    let mut factory_ids: Vec<String> = calls
        .lock()
        .expect("factory call log")
        .iter()
        .map(|session| session.as_str().to_string())
        .collect();
    factory_ids.sort();
    assert_eq!(
        factory_ids, child_ids,
        "the factory must be called once per child, with the session id it got"
    );

    let events = log.lock().expect("hooks log").clone();
    for id in &child_ids {
        assert!(
            events.contains(&format!("started:{id}")),
            "child {id} never reached run_started: {events:?}"
        );
        assert!(
            events.contains(&format!("finished:{id}")),
            "child {id} never reached run_finished: {events:?}"
        );
    }
    assert_eq!(
        events
            .iter()
            .filter(|event| event.starts_with("started:"))
            .count(),
        2,
        "exactly one run per child: {events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.starts_with("finished:"))
            .count(),
        2,
        "exactly one finish per child: {events:?}"
    );
}

#[tokio::test]
async fn factory_takes_precedence_over_the_shared_hooks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let shared_log = Arc::new(Mutex::new(Vec::new()));
    let factory_log = Arc::new(Mutex::new(Vec::new()));
    let host = new_host(dir.path(), vec![reply("only reply")])
        .with_hooks(Arc::new(RecordingHooks {
            session: "shared".to_string(),
            log: Arc::clone(&shared_log),
        }))
        .with_hooks_factory(recording_factory(
            Arc::new(Mutex::new(Vec::new())),
            Arc::clone(&factory_log),
        ));

    let outcome = host
        .run(&parent, spec("only child"))
        .await
        .expect("run child");
    let child_id = outcome.session_id.as_str().to_string();

    let events = factory_log.lock().expect("hooks log").clone();
    assert!(events.contains(&format!("started:{child_id}")));
    assert!(events.contains(&format!("finished:{child_id}")));
    assert!(
        shared_log.lock().expect("shared hooks log").is_empty(),
        "the shared sink must not observe a child that has factory hooks"
    );
}
