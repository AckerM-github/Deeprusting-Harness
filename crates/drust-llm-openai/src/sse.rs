//! Pure incremental parser for the chat-completions SSE stream.
//!
//! [`SseState`] is deliberately I/O-free and clock-free: response bytes go in,
//! [`LlmEvent`]s come out. The HTTP layer feeds the response stream through it
//! and asks for the assembled reply once the stream ends. Keeping the parser
//! pure is what makes the protocol logic testable against recorded samples.

use std::collections::BTreeMap;

use drust_llm::{LlmError, LlmEvent, ModelReply, ToolCall, Usage};
use drust_session::FinishReason;
use serde_json::Value;

/// Accumulated state of one assistant tool call while its arguments stream in.
#[derive(Debug, Default)]
struct PartialToolCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

/// Incremental SSE parser and reply assembler for one model call.
#[derive(Debug, Default)]
pub struct SseState {
    buffer: Vec<u8>,
    text: String,
    reasoning: String,
    tool_calls: BTreeMap<usize, PartialToolCall>,
    finish_reason: Option<FinishReason>,
    usage: Option<Usage>,
    done: bool,
    error: Option<LlmError>,
}

impl SseState {
    /// A fresh parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Assistant text assembled so far.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Reasoning text assembled so far.
    pub fn reasoning(&self) -> &str {
        &self.reasoning
    }

    /// Finish reason assembled so far; [`FinishReason::Stop`] until a provider
    /// chunk reports otherwise.
    pub fn finish_reason(&self) -> FinishReason {
        self.finish_reason.unwrap_or(FinishReason::Stop)
    }

    /// Token usage reported so far.
    pub fn usage(&self) -> Option<Usage> {
        self.usage
    }

    /// True once the stream delivered the `[DONE]` sentinel.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Take the first protocol or decode error the parser hit, if any.
    pub fn take_error(&mut self) -> Option<LlmError> {
        self.error.take()
    }

    /// Feed raw response bytes; return every event completed by this chunk.
    ///
    /// Event framing is buffered across calls, so an SSE frame may be split
    /// arbitrarily across chunk boundaries.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<LlmEvent> {
        let mut events = Vec::new();
        if self.done || self.error.is_some() {
            return events;
        }
        self.buffer.extend_from_slice(bytes);
        while let Some((end, next)) = find_separator(&self.buffer) {
            let event = self.buffer[..end].to_vec();
            self.buffer.drain(..next);
            self.handle_event(&event, &mut events);
            if self.done || self.error.is_some() {
                break;
            }
        }
        events
    }

    /// Consume the parser into the assembled tool calls, finish reason, and usage.
    pub fn finish(mut self) -> (Vec<ToolCall>, FinishReason, Option<Usage>) {
        let finish_reason = self.finish_reason();
        let tool_calls = self.take_tool_calls();
        (tool_calls, finish_reason, self.usage)
    }

    /// Consume the parser into a full [`ModelReply`].
    pub fn into_reply(mut self) -> ModelReply {
        let finish_reason = self.finish_reason();
        let tool_calls = self.take_tool_calls();
        ModelReply {
            text: std::mem::take(&mut self.text),
            reasoning: std::mem::take(&mut self.reasoning),
            tool_calls,
            finish_reason,
            usage: self.usage,
        }
    }

    /// Drain the partial calls into their finished form, ordered by provider index.
    fn take_tool_calls(&mut self) -> Vec<ToolCall> {
        std::mem::take(&mut self.tool_calls)
            .into_values()
            .map(|call| ToolCall {
                id: call.id.unwrap_or_default(),
                name: call.name.unwrap_or_default(),
                arguments: call.arguments,
            })
            .collect()
    }

    /// Parse one complete SSE frame.
    fn handle_event(&mut self, bytes: &[u8], events: &mut Vec<LlmEvent>) {
        let raw = String::from_utf8_lossy(bytes);
        let mut data = String::new();
        let mut has_data = false;
        for line in raw.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.starts_with(':') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("data:") {
                if has_data {
                    data.push('\n');
                }
                data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
                has_data = true;
            }
        }

        let payload = data.trim();
        if payload.is_empty() {
            return;
        }
        if payload == "[DONE]" {
            self.done = true;
            let reason = self.finish_reason();
            events.push(LlmEvent::Done(reason));
            return;
        }
        match serde_json::from_str::<Value>(payload) {
            Ok(chunk) => self.handle_chunk(&chunk, events),
            Err(err) => {
                if self.error.is_none() {
                    self.error = Some(LlmError::Decode(format!("invalid SSE JSON payload: {err}")));
                }
            }
        }
    }

    /// Fold one decoded `chat.completion.chunk` into the accumulated state.
    fn handle_chunk(&mut self, chunk: &Value, events: &mut Vec<LlmEvent>) {
        if let Some(usage_value) = chunk.get("usage").filter(|value| value.is_object()) {
            let usage = Usage {
                input_tokens: usage_value
                    .get("prompt_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                output_tokens: usage_value
                    .get("completion_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            };
            self.usage = Some(usage);
            events.push(LlmEvent::Usage(usage));
        }

        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return;
        };

        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(map_finish_reason(reason));
        }

        let Some(delta) = choice.get("delta") else {
            return;
        };
        if let Some(content) = delta.get("content").and_then(Value::as_str) {
            if !content.is_empty() {
                self.text.push_str(content);
                events.push(LlmEvent::TextDelta(content.to_string()));
            }
        }
        if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str) {
            if !reasoning.is_empty() {
                self.reasoning.push_str(reasoning);
                events.push(LlmEvent::ReasoningDelta(reasoning.to_string()));
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for (position, call) in calls.iter().enumerate() {
                self.handle_tool_call(position, call, events);
            }
        }
    }

    /// Fold one streamed tool-call fragment into its slot.
    fn handle_tool_call(&mut self, position: usize, call: &Value, events: &mut Vec<LlmEvent>) {
        let index = call
            .get("index")
            .and_then(Value::as_u64)
            .map(|value| value as usize)
            .unwrap_or(position);
        let slot = self.tool_calls.entry(index).or_default();
        let mut announce = slot.id.is_none() && slot.name.is_none();

        if let Some(id) = call.get("id").and_then(Value::as_str) {
            if !id.is_empty() && slot.id.as_deref() != Some(id) {
                slot.id = Some(id.to_string());
                announce = true;
            }
        }
        if let Some(name) = call
            .get("function")
            .and_then(|function| function.get("name"))
            .and_then(Value::as_str)
        {
            if !name.is_empty() && slot.name.as_deref() != Some(name) {
                slot.name = Some(name.to_string());
                announce = true;
            }
        }
        if announce {
            events.push(LlmEvent::ToolCallStarted {
                index,
                id: slot.id.clone().unwrap_or_default(),
                name: slot.name.clone().unwrap_or_default(),
            });
        }
        if let Some(fragment) = call
            .get("function")
            .and_then(|function| function.get("arguments"))
            .and_then(Value::as_str)
        {
            if !fragment.is_empty() {
                slot.arguments.push_str(fragment);
                events.push(LlmEvent::ToolCallArgsDelta {
                    index,
                    delta: fragment.to_string(),
                });
            }
        }
    }
}

/// Find the earliest `\n\n` or `\r\n\r\n` frame separator.
///
/// Returns `(event_end, frame_end)`, where the event bytes end just before the
/// blank line. Incomplete separators at the tail stay buffered.
fn find_separator(buffer: &[u8]) -> Option<(usize, usize)> {
    let mut index = 0;
    while index < buffer.len() {
        if index + 4 <= buffer.len()
            && buffer[index] == b'\r'
            && buffer[index + 1] == b'\n'
            && buffer[index + 2] == b'\r'
            && buffer[index + 3] == b'\n'
        {
            return Some((index, index + 4));
        }
        if index + 2 <= buffer.len() && buffer[index] == b'\n' && buffer[index + 1] == b'\n' {
            return Some((index, index + 2));
        }
        index += 1;
    }
    None
}

/// Map the provider's `finish_reason` string onto the native enum.
fn map_finish_reason(reason: &str) -> FinishReason {
    match reason {
        "tool_calls" => FinishReason::ToolCalls,
        "length" => FinishReason::Length,
        "content_filter" => FinishReason::ContentFilter,
        "error" => FinishReason::Error,
        "stop" => FinishReason::Stop,
        _ => FinishReason::Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_llm::LlmEvent;

    const DONE_FRAME: &str = "data: [DONE]\n\n";

    #[test]
    fn text_deltas_are_streamed_and_assembled() {
        const CHUNK_1: &str = concat!(
            r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"Hello"},"finish_reason":null}]}"#,
            "\n\n"
        );
        const CHUNK_2: &str = concat!(
            r#"data: {"choices":[{"index":0,"delta":{"content":", "},"finish_reason":null}]}"#,
            "\n\n"
        );
        const CHUNK_3: &str = concat!(
            r#"data: {"choices":[{"index":0,"delta":{"content":"world"},"finish_reason":"stop"}]}"#,
            "\n\n"
        );

        let mut state = SseState::new();
        let mut events = Vec::new();
        events.extend(state.feed(CHUNK_1.as_bytes()));
        events.extend(state.feed(CHUNK_2.as_bytes()));
        events.extend(state.feed(CHUNK_3.as_bytes()));
        events.extend(state.feed(DONE_FRAME.as_bytes()));

        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                LlmEvent::TextDelta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["Hello", ", ", "world"]);
        assert!(events
            .iter()
            .any(|event| matches!(event, LlmEvent::Done(FinishReason::Stop))));
        assert!(state.is_done());

        let reply = state.into_reply();
        assert_eq!(reply.text, "Hello, world");
        assert_eq!(reply.reasoning, "");
        assert_eq!(reply.finish_reason, FinishReason::Stop);
        assert!(reply.tool_calls.is_empty());
        assert!(reply.usage.is_none());
    }

    #[test]
    fn reasoning_content_becomes_reasoning_deltas() {
        const CHUNK_1: &str = concat!(
            r#"data: {"choices":[{"index":0,"delta":{"reasoning_content":"Let me think."},"finish_reason":null}]}"#,
            "\n\n"
        );
        const CHUNK_2: &str = concat!(
            r#"data: {"choices":[{"index":0,"delta":{"reasoning_content":" Then 42."},"finish_reason":null}]}"#,
            "\n\n"
        );
        const CHUNK_3: &str = concat!(
            r#"data: {"choices":[{"index":0,"delta":{"content":"42"},"finish_reason":"stop"}]}"#,
            "\n\n"
        );

        let mut state = SseState::new();
        let mut events = Vec::new();
        events.extend(state.feed(CHUNK_1.as_bytes()));
        events.extend(state.feed(CHUNK_2.as_bytes()));
        events.extend(state.feed(CHUNK_3.as_bytes()));
        events.extend(state.feed(DONE_FRAME.as_bytes()));

        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                LlmEvent::ReasoningDelta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["Let me think.", " Then 42."]);

        let reply = state.into_reply();
        assert_eq!(reply.reasoning, "Let me think. Then 42.");
        assert_eq!(reply.text, "42");
    }

    #[test]
    fn fragmented_tool_call_is_reassembled() {
        const TOOL_STREAM: &str = concat!(
            r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_abc123","type":"function","function":{"name":"get_weather","arguments":"{\"city\":"}}]},"finish_reason":null}]}"#,
            "\n\n",
            r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Paris\""}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"}"}}]},"finish_reason":"tool_calls"}]}"#,
            "\n\n",
            "data: [DONE]\n\n"
        );

        let mut state = SseState::new();
        let events = state.feed(TOOL_STREAM.as_bytes());

        let started: Vec<&LlmEvent> = events
            .iter()
            .filter(|event| matches!(event, LlmEvent::ToolCallStarted { .. }))
            .collect();
        assert_eq!(started.len(), 1, "tool call must be announced exactly once");
        match started[0] {
            LlmEvent::ToolCallStarted { index, id, name } => {
                assert_eq!(*index, 0);
                assert_eq!(id, "call_abc123");
                assert_eq!(name, "get_weather");
            }
            _ => unreachable!(),
        }

        let mut arguments = String::new();
        for event in &events {
            if let LlmEvent::ToolCallArgsDelta { index, delta } = event {
                assert_eq!(*index, 0);
                arguments.push_str(delta);
            }
        }
        assert_eq!(arguments, r#"{"city":"Paris"}"#);

        let reply = state.into_reply();
        assert_eq!(reply.finish_reason, FinishReason::ToolCalls);
        assert_eq!(reply.text, "");
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(
            reply.tool_calls[0],
            ToolCall {
                id: "call_abc123".to_string(),
                name: "get_weather".to_string(),
                arguments: r#"{"city":"Paris"}"#.to_string(),
            }
        );
    }

    #[test]
    fn usage_only_chunk_and_done_are_parsed() {
        const USAGE_STREAM: &str = concat!(
            r#"data: {"choices":[{"index":0,"delta":{"content":"done"},"finish_reason":"stop"}]}"#,
            "\n\n",
            r#"data: {"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":7,"total_tokens":19}}"#,
            "\n\n",
            "data: [DONE]\n\n"
        );

        let mut state = SseState::new();
        let events = state.feed(USAGE_STREAM.as_bytes());

        assert!(state.is_done());
        assert_eq!(
            state.usage(),
            Some(Usage {
                input_tokens: 12,
                output_tokens: 7
            })
        );
        assert!(events.iter().any(|event| matches!(
            event,
            LlmEvent::Usage(usage) if usage.input_tokens == 12 && usage.output_tokens == 7
        )));
        assert!(events
            .iter()
            .any(|event| matches!(event, LlmEvent::Done(FinishReason::Stop))));

        let (tool_calls, finish_reason, usage) = state.finish();
        assert!(tool_calls.is_empty());
        assert_eq!(finish_reason, FinishReason::Stop);
        assert_eq!(
            usage,
            Some(Usage {
                input_tokens: 12,
                output_tokens: 7
            })
        );
    }

    #[test]
    fn frames_split_across_byte_boundaries_and_crlf_are_tolerated() {
        const CRLF_STREAM: &str = concat!(
            r#"data: {"choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":"stop"}]}"#,
            "\r\n\r\n",
            "data: [DONE]\r\n\r\n"
        );

        let mut state = SseState::new();
        let mut events = Vec::new();
        for byte in CRLF_STREAM.as_bytes() {
            events.extend(state.feed(std::slice::from_ref(byte)));
        }

        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                LlmEvent::TextDelta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["hi"]);
        assert!(state.is_done());
        let reply = state.into_reply();
        assert_eq!(reply.text, "hi");
        assert_eq!(reply.finish_reason, FinishReason::Stop);
    }

    #[test]
    fn malformed_json_sets_a_decode_error() {
        let mut state = SseState::new();
        let events = state.feed(b"data: not-json\n\n");
        assert!(events.is_empty());
        assert!(matches!(state.take_error(), Some(LlmError::Decode(_))));
    }
}
