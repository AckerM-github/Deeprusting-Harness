//! Replay recorded model replies from a fixture file, without any network.
//!
//! A fixture is JSONL: one JSON object per model call, in the exact order the
//! agent will ask for them. Each line looks like this:
//!
//! {"request_hash":"<sha256>","text":"hello","reasoning":"","tool_calls":[],"finish_reason":"stop","usage":{"input_tokens":12,"output_tokens":3}}
//!
//! Lines whose request_hash is null or absent are replayed purely by position;
//! when it is present and non-empty it is checked against request_digest of the
//! incoming request, which catches a fixture that drifts away from the prompt or
//! transcript it was recorded against.

use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use drust_core::Part;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall, Usage};
use drust_session::FinishReason;

use crate::error::EvalError;

/// Model id the evaluation harness sends to the agent loop.
pub const REPLAY_MODEL: &str = "eval-replay";

/// One tool call inside a recorded reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedToolCall {
    /// Tool-call id echoed back into the model-facing transcript.
    pub id: String,
    /// Tool name to invoke.
    pub name: String,
    /// Raw JSON arguments as the tool receives them.
    pub arguments: String,
}

/// One recorded model call: the payload half of a fixture line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recording {
    /// Optional sha256 of the request this recording answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_hash: Option<String>,
    /// Assistant text.
    #[serde(default)]
    pub text: String,
    /// Assistant reasoning, when the model exposed it.
    #[serde(default)]
    pub reasoning: String,
    /// Tool calls the model asked for.
    #[serde(default)]
    pub tool_calls: Vec<RecordedToolCall>,
    /// Finish reason as a snake_case string ("stop", "tool_calls", ...).
    #[serde(default = "default_finish_reason")]
    pub finish_reason: String,
    /// Token accounting, when recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            request_hash: None,
            text: String::new(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish_reason: default_finish_reason(),
            usage: None,
        }
    }
}

impl Recording {
    /// Record a reply the provider just produced, ready to be serialized.
    pub fn from_reply(reply: ModelReply) -> Self {
        Self {
            request_hash: None,
            text: reply.text,
            reasoning: reply.reasoning,
            tool_calls: reply
                .tool_calls
                .into_iter()
                .map(|call| RecordedToolCall {
                    id: call.id,
                    name: call.name,
                    arguments: call.arguments,
                })
                .collect(),
            finish_reason: finish_reason_name(reply.finish_reason).to_string(),
            usage: reply.usage,
        }
    }

    /// Turn the recording back into a provider reply.
    ///
    /// Fails when finish_reason is not one of the known snake_case values.
    pub fn to_reply(&self) -> Result<ModelReply, String> {
        Ok(ModelReply {
            text: self.text.clone(),
            reasoning: self.reasoning.clone(),
            tool_calls: self
                .tool_calls
                .iter()
                .map(|call| ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                })
                .collect(),
            finish_reason: parse_finish_reason(&self.finish_reason)?,
            usage: self.usage,
        })
    }
}

fn default_finish_reason() -> String {
    "stop".to_string()
}

fn parse_finish_reason(value: &str) -> Result<FinishReason, String> {
    match value {
        "stop" => Ok(FinishReason::Stop),
        "tool_calls" => Ok(FinishReason::ToolCalls),
        "length" => Ok(FinishReason::Length),
        "error" => Ok(FinishReason::Error),
        "aborted" => Ok(FinishReason::Aborted),
        "content_filter" => Ok(FinishReason::ContentFilter),
        other => Err(format!(
            "unknown finish_reason {other:?}; expected one of stop, tool_calls, length, error, aborted, content_filter"
        )),
    }
}

fn finish_reason_name(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop => "stop",
        FinishReason::ToolCalls => "tool_calls",
        FinishReason::Length => "length",
        FinishReason::Error => "error",
        FinishReason::Aborted => "aborted",
        FinishReason::ContentFilter => "content_filter",
    }
}

/// sha256 fingerprint of everything in a request that should influence the
/// reply.
///
/// Deliberately excludes message ids, timestamps, and tool-call ids: a replay
/// transcript is reconstructed with fresh identifiers, so including them would
/// make every recorded hash useless. Role names and message order are included.
pub fn request_digest(request: &ModelRequest) -> String {
    let mut hasher = Sha256::new();
    feed(&mut hasher, request.model.as_bytes());
    match request.system.as_deref() {
        Some(system) => {
            hasher.update([1u8]);
            feed(&mut hasher, system.as_bytes());
        }
        None => hasher.update([0u8]),
    }
    hasher.update((request.tools.len() as u64).to_le_bytes());
    for tool in &request.tools {
        feed(&mut hasher, tool.name.as_bytes());
        feed(&mut hasher, tool.description.as_bytes());
        feed(&mut hasher, tool.parameters.to_string().as_bytes());
    }
    hasher.update((request.messages.len() as u64).to_le_bytes());
    for message in &request.messages {
        feed(&mut hasher, message.role.as_str().as_bytes());
        hasher.update((message.content.len() as u64).to_le_bytes());
        for part in &message.content {
            match part {
                Part::Text { text } => {
                    hasher.update([0u8]);
                    feed(&mut hasher, text.as_bytes());
                }
                Part::Reasoning { text } => {
                    hasher.update([1u8]);
                    feed(&mut hasher, text.as_bytes());
                }
                Part::ToolCall {
                    name, arguments, ..
                } => {
                    hasher.update([2u8]);
                    feed(&mut hasher, name.as_bytes());
                    feed(&mut hasher, arguments.as_bytes());
                }
                Part::Image {
                    attachment,
                    media_type,
                } => {
                    hasher.update([3u8]);
                    feed(&mut hasher, attachment.as_bytes());
                    feed(&mut hasher, media_type.as_str().as_bytes());
                }
            }
        }
    }
    match request.temperature {
        Some(value) => {
            hasher.update([1u8]);
            feed(&mut hasher, value.to_bits().to_le_bytes().as_slice());
        }
        None => hasher.update([0u8]),
    }
    match request.max_tokens {
        Some(value) => {
            hasher.update([1u8]);
            feed(&mut hasher, value.to_le_bytes().as_slice());
        }
        None => hasher.update([0u8]),
    }
    hex::encode(hasher.finalize())
}

fn feed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

async fn send_event(tx: &mpsc::Sender<LlmEvent>, event: LlmEvent) -> Result<(), LlmError> {
    tx.send(event).await.map_err(|_| LlmError::Cancelled)
}

/// An LlmProvider that answers from a recorded fixture instead of the network.
///
/// Calls are served strictly in fixture order. Every request consumes one
/// recording; asking for more calls than the fixture holds returns
/// LlmError::Protocol rather than pretending the model went quiet. When the
/// next recording carries a request_hash it must match request_digest of the
/// request, otherwise the provider refuses with LlmError::Protocol.
#[derive(Debug)]
pub struct ReplayProvider {
    name: String,
    recordings: Vec<Recording>,
    cursor: Mutex<usize>,
}

impl ReplayProvider {
    /// Build a provider from already-parsed recordings.
    pub fn from_recordings(recordings: Vec<Recording>) -> Self {
        Self {
            name: "replay".to_string(),
            recordings,
            cursor: Mutex::new(0),
        }
    }

    /// Load a provider from a JSONL fixture file.
    ///
    /// Blank lines are ignored. Any other unparsable line is reported with its
    /// 1-based line number.
    pub fn from_jsonl(path: impl AsRef<Path>) -> Result<Self, EvalError> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)?;
        Self::parse_jsonl(path, &text)
    }

    /// Load a provider from an in-memory JSONL fixture.
    pub fn from_jsonl_str(text: &str) -> Result<Self, EvalError> {
        Self::parse_jsonl(Path::new("<memory>"), text)
    }

    fn parse_jsonl(path: &Path, text: &str) -> Result<Self, EvalError> {
        let mut recordings = Vec::new();
        for (index, raw_line) in text.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let recording =
                serde_json::from_str::<Recording>(line).map_err(|error| EvalError::Fixture {
                    path: path.to_path_buf(),
                    line: index + 1,
                    message: error.to_string(),
                })?;
            recordings.push(recording);
        }
        Ok(Self::from_recordings(recordings))
    }

    /// Override the provider name reported to the agent loop.
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// The fixture the provider replays.
    pub fn recordings(&self) -> &[Recording] {
        &self.recordings
    }

    /// How many recordings have already been consumed.
    pub fn consumed(&self) -> usize {
        self.cursor.lock().map_or(0, |cursor| *cursor)
    }

    /// How many recordings are still available.
    pub fn remaining(&self) -> usize {
        self.recordings.len().saturating_sub(self.consumed())
    }

    /// Rewind to the first recording so the same fixture can serve another run.
    pub fn reset(&self) {
        if let Ok(mut cursor) = self.cursor.lock() {
            *cursor = 0;
        }
    }
}

#[async_trait]
impl LlmProvider for ReplayProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn stream(
        &self,
        request: ModelRequest,
        tx: mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        let recording = {
            let mut cursor = self
                .cursor
                .lock()
                .map_err(|_| LlmError::Protocol("replay cursor lock poisoned".to_string()))?;
            if *cursor >= self.recordings.len() {
                return Err(LlmError::Protocol(format!(
                    "replay fixture exhausted: call {} requested but the fixture holds {} recording(s)",
                    *cursor + 1,
                    self.recordings.len()
                )));
            }
            let recording = self.recordings[*cursor].clone();
            *cursor += 1;
            recording
        };

        if let Some(expected) = recording
            .request_hash
            .as_deref()
            .filter(|hash| !hash.is_empty())
        {
            let actual = request_digest(&request);
            if actual != expected {
                return Err(LlmError::Protocol(format!(
                    "replay request hash mismatch: fixture expects {expected}, request digests to {actual}"
                )));
            }
        }

        let reply = recording
            .to_reply()
            .map_err(|message| LlmError::Decode(format!("invalid recorded reply: {message}")))?;

        if !reply.text.is_empty() {
            send_event(&tx, LlmEvent::TextDelta(reply.text.clone())).await?;
        }
        if !reply.reasoning.is_empty() {
            send_event(&tx, LlmEvent::ReasoningDelta(reply.reasoning.clone())).await?;
        }
        for (index, call) in reply.tool_calls.iter().enumerate() {
            send_event(
                &tx,
                LlmEvent::ToolCallStarted {
                    index,
                    id: call.id.clone(),
                    name: call.name.clone(),
                },
            )
            .await?;
            send_event(
                &tx,
                LlmEvent::ToolCallArgsDelta {
                    index,
                    delta: call.arguments.clone(),
                },
            )
            .await?;
        }
        if let Some(usage) = reply.usage {
            send_event(&tx, LlmEvent::Usage(usage)).await?;
        }
        send_event(&tx, LlmEvent::Done(reply.finish_reason)).await?;
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_core::{Message, MessageId, MessageSource};
    use tokio::sync::mpsc;

    fn request(text: &str) -> ModelRequest {
        ModelRequest {
            model: REPLAY_MODEL.to_string(),
            system: None,
            messages: vec![Message::user(text, 0, MessageSource::User)],
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
        }
    }

    fn drain(rx: &mut mpsc::Receiver<LlmEvent>) -> Vec<LlmEvent> {
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        events
    }

    #[tokio::test]
    async fn jsonl_fixture_replays_calls_in_order() {
        let jsonl = r#"{"text":"first","finish_reason":"stop","usage":{"input_tokens":3,"output_tokens":2}}
{"reasoning":"think","tool_calls":[{"id":"call-1","name":"echo","arguments":"{\"text\":\"x\"}"}],"finish_reason":"tool_calls"}"#;
        let provider = ReplayProvider::from_jsonl_str(jsonl).expect("fixture parses");
        assert_eq!(provider.recordings().len(), 2);

        let (tx, mut rx) = mpsc::channel(16);
        let reply = provider
            .stream(request("hi"), tx)
            .await
            .expect("first reply");
        assert_eq!(reply.text, "first");
        assert_eq!(reply.finish_reason, FinishReason::Stop);
        assert_eq!(
            reply.usage,
            Some(Usage {
                input_tokens: 3,
                output_tokens: 2
            })
        );
        let events = drain(&mut rx);
        assert!(matches!(events[0], LlmEvent::TextDelta(ref delta) if delta == "first"));
        assert!(events
            .iter()
            .any(|event| matches!(event, LlmEvent::Usage(_))));
        assert!(matches!(
            events.last(),
            Some(LlmEvent::Done(FinishReason::Stop))
        ));

        let (tx, mut rx) = mpsc::channel(16);
        let reply = provider
            .stream(request("hi again"), tx)
            .await
            .expect("second reply");
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(reply.tool_calls[0].name, "echo");
        assert_eq!(reply.finish_reason, FinishReason::ToolCalls);
        let events = drain(&mut rx);
        assert!(events
            .iter()
            .any(|event| matches!(event, LlmEvent::ReasoningDelta(_))));
        assert!(events
            .iter()
            .any(|event| matches!(event, LlmEvent::ToolCallStarted { index: 0, .. })));
        assert!(matches!(
            events.last(),
            Some(LlmEvent::Done(FinishReason::ToolCalls))
        ));
        assert_eq!(provider.consumed(), 2);
        assert_eq!(provider.remaining(), 0);

        let (tx, _rx) = mpsc::channel(16);
        match provider.stream(request("one too many"), tx).await {
            Ok(reply) => panic!("fixture should be exhausted, got {:?}", reply.text),
            Err(error) => assert!(
                error.to_string().contains("replay fixture exhausted"),
                "unexpected error: {error}"
            ),
        }
    }

    #[tokio::test]
    async fn recorded_request_hash_is_checked_when_present() {
        let prompt_request = request("hello");
        let digest = request_digest(&prompt_request);
        let provider = ReplayProvider::from_recordings(vec![Recording {
            request_hash: Some(digest),
            text: "ok".to_string(),
            ..Recording::default()
        }]);
        let (tx, _rx) = mpsc::channel(8);
        let reply = provider
            .stream(request("hello"), tx)
            .await
            .expect("matching hash replays");
        assert_eq!(reply.text, "ok");

        let provider = ReplayProvider::from_recordings(vec![Recording {
            request_hash: Some("0".repeat(64)),
            ..Recording::default()
        }]);
        let (tx, _rx) = mpsc::channel(8);
        match provider.stream(request("hello"), tx).await {
            Ok(reply) => panic!("mismatched hash must fail, got {:?}", reply.text),
            Err(error) => assert!(
                error.to_string().contains("request hash mismatch"),
                "unexpected error: {error}"
            ),
        }
    }

    #[test]
    fn request_digest_ignores_ids_and_timestamps() {
        let first = request("hello");
        let mut second = request("hello");
        second.messages[0].id = MessageId::new();
        second.messages[0].created_at = 42;
        assert_eq!(request_digest(&first), request_digest(&second));

        let mut with_call = request("hello");
        let call = |id: &str| Part::ToolCall {
            id: id.to_string(),
            name: "echo".to_string(),
            arguments: "{\"text\":\"hi\"}".to_string(),
        };
        with_call.messages[0].content.push(call("call-a"));
        let mut other_id = request("hello");
        other_id.messages[0].content.push(call("call-b"));
        assert_eq!(request_digest(&with_call), request_digest(&other_id));

        assert_ne!(request_digest(&first), request_digest(&request("bye")));
        let mut with_temperature = request("hello");
        with_temperature.temperature = Some(0.2);
        assert_ne!(request_digest(&first), request_digest(&with_temperature));
    }

    #[test]
    fn malformed_fixture_line_reports_its_number() {
        match ReplayProvider::from_jsonl_str("{\"text\":\"ok\"}\nnot json\n") {
            Ok(_) => panic!("malformed fixture must fail"),
            Err(EvalError::Fixture { line, message, .. }) => {
                assert_eq!(line, 2);
                assert!(!message.is_empty());
            }
            Err(other) => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn recording_round_trips_a_model_reply() {
        let reply = ModelReply {
            text: "hello".to_string(),
            reasoning: "because".to_string(),
            tool_calls: vec![ToolCall {
                id: "call-1".to_string(),
                name: "echo".to_string(),
                arguments: "{\"text\":\"hi\"}".to_string(),
            }],
            finish_reason: FinishReason::ToolCalls,
            usage: Some(Usage {
                input_tokens: 5,
                output_tokens: 6,
            }),
        };
        let restored = Recording::from_reply(reply).to_reply().expect("round trip");
        assert_eq!(restored.text, "hello");
        assert_eq!(restored.reasoning, "because");
        assert_eq!(restored.tool_calls.len(), 1);
        assert_eq!(restored.tool_calls[0].id, "call-1");
        assert_eq!(restored.finish_reason, FinishReason::ToolCalls);
        assert!(restored.usage.is_some());
    }

    #[test]
    fn unknown_finish_reason_is_rejected() {
        let recording = Recording {
            finish_reason: "vibes".to_string(),
            ..Recording::default()
        };
        assert!(recording.to_reply().is_err());
    }
}
