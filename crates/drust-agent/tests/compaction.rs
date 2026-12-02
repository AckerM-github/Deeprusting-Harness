//! Compaction end to end: a long transcript is summarised, and the next model
//! request sees the compressed conversation. No network involved.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use drust_agent::{AgentLoop, CompactionPolicy, RunHooks};
use drust_core::{Message, MessageId, MessageSource, RunId, SessionId, StepId, TraceId, TurnId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_session::{
    fold, read_session, EventIds, EventKind, FinishReason, MessageData, Origin, RunStatus,
    SessionHeader, SessionWriter,
};
use drust_tools::Registry;

struct Scripted {
    replies: Mutex<VecDeque<ModelReply>>,
    requests: Mutex<Vec<ModelRequest>>,
}

impl Scripted {
    fn new(replies: Vec<ModelReply>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<ModelRequest> {
        let mut guard = self.requests.lock().expect("requests lock");
        std::mem::take(&mut *guard)
    }
}

#[async_trait]
impl LlmProvider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn stream(
        &self,
        request: ModelRequest,
        tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        self.requests
            .lock()
            .map_err(|_| LlmError::Protocol("scripted provider poisoned".into()))?
            .push(request);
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

fn reply(text: &str, finish: FinishReason) -> ModelReply {
    ModelReply {
        text: text.to_string(),
        reasoning: String::new(),
        tool_calls: Vec::new(),
        finish_reason: finish,
        usage: Some(drust_llm::Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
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

#[derive(Default)]
struct Recorder {
    compacted: Mutex<Vec<(String, usize, u64)>>,
}

impl RunHooks for Recorder {
    fn compacted(&self, id: &str, covered: usize, summary_tokens: u64) {
        self.compacted
            .lock()
            .expect("hooks lock")
            .push((id.to_string(), covered, summary_tokens));
    }
}

#[tokio::test]
async fn compaction_summarises_the_oldest_block_and_shrinks_the_context() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let session_id = writer.session_id().as_str().to_string();

    // Four older user messages, long enough that the rough estimate passes the
    // test threshold.
    let prior: Vec<Message> = (0..4)
        .map(|index| {
            Message::user(
                format!("prior {index} {}", "x".repeat(800)),
                1_700_000_000_000 + index,
                MessageSource::User,
            )
        })
        .collect();
    let prior_ids: Vec<MessageId> = prior.iter().map(|message| message.id.clone()).collect();
    let prior_ids = prior_ids.as_slice();

    let run = RunId::new();
    let turn = TurnId::new();
    let step = StepId::new();
    let trace = TraceId::new();
    for message in &prior {
        writer
            .append(
                EventIds::step(run.clone(), turn.clone(), step.clone(), trace.clone()),
                EventKind::UserMessage(MessageData {
                    message: message.clone(),
                }),
            )
            .expect("append prior message");
    }

    let summary_text = "summary: four prior messages were compacted";
    let provider = Arc::new(Scripted::new(vec![
        reply(summary_text, FinishReason::Stop),
        reply("final answer", FinishReason::Stop),
    ]));
    let recorder = Arc::new(Recorder::default());
    let policy = CompactionPolicy {
        threshold_tokens: 500,
        keep_recent: 2,
        min_messages: 2,
        target_tokens: None,
    };
    let agent = AgentLoop::new(provider.clone(), "scripted-1", Registry::new())
        .with_compaction(policy)
        .with_hooks(recorder.clone());

    let result = agent.run(&mut writer, "the prompt").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(result.steps, 1);
    assert_eq!(result.final_text, "final answer");

    // The first request was the summary call; the second saw the compaction.
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].tools.is_empty());
    assert_eq!(requests[0].temperature, Some(0.0));
    assert!(
        requests[0]
            .system
            .as_deref()
            .expect("summary needs a system prompt")
            .contains("summary body only"),
        "the summary prompt must say to output the body only"
    );
    assert_eq!(requests[0].messages.len(), 3);
    for (index, id) in prior_ids[..3].iter().enumerate() {
        assert_eq!(&requests[0].messages[index].id, id);
    }
    assert_eq!(requests[1].messages.len(), 3);
    assert_eq!(requests[1].messages[0].text(), summary_text);
    assert_eq!(requests[1].messages[1].text(), prior[3].text());
    assert_eq!(requests[1].messages[2].text(), "the prompt");

    // The log carries exactly one compaction, for the block select_range picked.
    let loaded = read_session(dir.path(), writer.session_id().clone()).expect("read session");
    for (index, event) in loaded.events.iter().enumerate() {
        assert_eq!(event.seq, index as u64 + 1, "seq must stay contiguous");
    }
    let compactions: Vec<_> = loaded
        .events
        .iter()
        .filter(|event| event.kind.name() == "compaction.done")
        .collect();
    assert_eq!(compactions.len(), 1, "exactly one compaction.done");
    let data = match &compactions[0].kind {
        EventKind::CompactionDone(data) => data,
        other => panic!("unexpected event kind: {other:?}"),
    };
    assert_eq!(data.covers, prior_ids[..3]);
    let expected_id = drust_agent::compaction_id(&session_id, &prior_ids[0], &prior_ids[2]);
    assert_eq!(data.compaction_id, expected_id);
    assert_eq!(data.message.text(), summary_text);
    assert!(matches!(
        data.message.source,
        MessageSource::Compaction { .. }
    ));

    // Folding the whole log gives the compressed view the loop saw.
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    // Four messages replace the five the loop started from, and the summary
    // stands where the covered block stood.
    assert_eq!(view.messages.len(), 4);
    assert_eq!(view.messages[0].text(), summary_text);
    assert_eq!(view.messages[1].text(), prior[3].text());
    assert_eq!(view.messages[2].text(), "the prompt");
    assert_eq!(view.messages[3].text(), "final answer");
    assert_eq!(view.last_message_id.as_ref(), Some(&view.messages[3].id));
    assert_eq!(view.last_seq, loaded.events.len() as u64);

    // The policy and the log agree on what was covered.
    let mut original = prior.clone();
    original.push(Message::user(
        "the prompt",
        1_700_000_000_100,
        MessageSource::User,
    ));
    assert_eq!(drust_agent::select_range(&original, &policy), Some((0, 3)));

    let calls = recorder.compacted.lock().expect("hooks lock").clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, expected_id);
    assert_eq!(calls[0].1, 3);
    assert!(calls[0].2 > 0);
}
