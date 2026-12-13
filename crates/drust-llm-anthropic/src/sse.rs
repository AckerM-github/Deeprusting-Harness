//! Pure incremental parser for the Anthropic Messages SSE stream.
//!
//! The stream is event-typed: message_start, then one content_block_start and a
//! series of content_block_delta per block, then message_delta with the stop
//! reason and output token count, then message_stop. SseState is deliberately
//! I/O-free: response bytes go in, LlmEvents come out, and the assembled
//! ModelReply is available once the stream ends.

use std::collections::BTreeMap;

use drust_llm::{LlmError, LlmEvent, ModelReply, ToolCall, Usage};
use drust_session::FinishReason;
use serde_json::Value;

/// Accumulated state of one tool_use block while its input JSON streams in.
#[derive(Debug, Default)]
struct PartialToolCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

/// Incremental SSE parser and reply assembler for one Messages API call.
#[derive(Debug, Default)]
pub struct SseState {
    buffer: Vec<u8>,
    text: String,
    reasoning: String,
    tool_calls: BTreeMap<usize, PartialToolCall>,
    finish_reason: Option<FinishReason>,
    input_tokens: u64,
    output_tokens: u64,
    saw_usage: bool,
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

    /// Finish reason assembled so far; Stop until an event reports otherwise.
    pub fn finish_reason(&self) -> FinishReason {
        self.finish_reason.unwrap_or(FinishReason::Stop)
    }

    /// Token usage reported so far, once message_delta carried output tokens.
    pub fn usage(&self) -> Option<Usage> {
        self.saw_usage.then_some(Usage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
        })
    }

    /// True once message_stop arrived.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Take the first protocol or decode error the parser hit, if any.
    pub fn take_error(&mut self) -> Option<LlmError> {
        self.error.take()
    }

    /// Feed raw response bytes; return every event completed by this chunk.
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
        (tool_calls, finish_reason, self.usage())
    }

    /// Consume the parser into a full ModelReply.
    pub fn into_reply(mut self) -> ModelReply {
        let finish_reason = self.finish_reason();
        let tool_calls = self.take_tool_calls();
        ModelReply {
            text: std::mem::take(&mut self.text),
            reasoning: std::mem::take(&mut self.reasoning),
            tool_calls,
            finish_reason,
            usage: self.usage(),
        }
    }

    /// Drain the partial calls into their finished form, ordered by block index.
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

    /// Parse one complete SSE frame (its data lines) and dispatch it.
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
        match serde_json::from_str::<Value>(payload) {
            Ok(chunk) => self.handle_chunk(&chunk, events),
            Err(err) => {
                if self.error.is_none() {
                    self.error = Some(LlmError::Decode(format!("invalid SSE JSON payload: {err}")));
                }
            }
        }
    }

    /// Fold one decoded stream event into the accumulated state.
    fn handle_chunk(&mut self, chunk: &Value, events: &mut Vec<LlmEvent>) {
        match chunk.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(usage) = chunk.pointer("/message/usage") {
                    self.input_tokens = usage
                        .get("input_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.input_tokens);
                }
            }
            Some("content_block_start") => self.handle_block_start(chunk, events),
            Some("content_block_delta") => self.handle_block_delta(chunk, events),
            Some("message_delta") => self.handle_message_delta(chunk, events),
            Some("message_stop") => {
                self.done = true;
                let reason = self.finish_reason();
                events.push(LlmEvent::Done(reason));
            }
            Some("error") => {
                let error_type = chunk
                    .pointer("/error/type")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let message = chunk
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("no message");
                if self.error.is_none() {
                    self.error = Some(LlmError::Protocol(format!(
                        "anthropic stream error: {error_type}: {message}"
                    )));
                }
            }
            Some("ping") | Some(_) | None => {}
        }
    }

    /// content_block_start: announce a tool_use block, ignore text and thinking.
    fn handle_block_start(&mut self, chunk: &Value, events: &mut Vec<LlmEvent>) {
        let index = index_of(chunk);
        let Some(block) = chunk.get("content_block") else {
            return;
        };
        let kind = block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind != "tool_use" {
            return;
        }
        let slot = self.tool_calls.entry(index).or_default();
        slot.id = block.get("id").and_then(Value::as_str).map(str::to_string);
        slot.name = block
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string);
        events.push(LlmEvent::ToolCallStarted {
            index,
            id: slot.id.clone().unwrap_or_default(),
            name: slot.name.clone().unwrap_or_default(),
        });
        if let Some(input) = block.get("input").filter(|value| !value.is_null()) {
            let initial = serde_json::to_string(input).unwrap_or_default();
            if !initial.is_empty() && initial != "{}" {
                slot.arguments.push_str(&initial);
                events.push(LlmEvent::ToolCallArgsDelta {
                    index,
                    delta: initial,
                });
            }
        }
    }

    /// content_block_delta: text, thinking, or a fragment of tool_use input.
    fn handle_block_delta(&mut self, chunk: &Value, events: &mut Vec<LlmEvent>) {
        let index = index_of(chunk);
        let Some(delta) = chunk.get("delta") else {
            return;
        };
        match delta.get("type").and_then(Value::as_str) {
            Some("text_delta") => {
                if let Some(text) = delta.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        self.text.push_str(text);
                        events.push(LlmEvent::TextDelta(text.to_string()));
                    }
                }
            }
            Some("thinking_delta") => {
                if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                    if !text.is_empty() {
                        self.reasoning.push_str(text);
                        events.push(LlmEvent::ReasoningDelta(text.to_string()));
                    }
                }
            }
            Some("input_json_delta") => {
                if let Some(fragment) = delta.get("partial_json").and_then(Value::as_str) {
                    if !fragment.is_empty() {
                        self.tool_calls
                            .entry(index)
                            .or_default()
                            .arguments
                            .push_str(fragment);
                        events.push(LlmEvent::ToolCallArgsDelta {
                            index,
                            delta: fragment.to_string(),
                        });
                    }
                }
            }
            // signature_delta and unknown delta kinds carry no model-visible text.
            Some(_) | None => {}
        }
    }

    /// message_delta: stop reason and the output token count.
    fn handle_message_delta(&mut self, chunk: &Value, events: &mut Vec<LlmEvent>) {
        if let Some(reason) = chunk.pointer("/delta/stop_reason").and_then(Value::as_str) {
            self.finish_reason = Some(map_stop_reason(reason));
        }
        if let Some(output) = chunk
            .pointer("/usage/output_tokens")
            .and_then(Value::as_u64)
        {
            self.output_tokens = output;
            self.saw_usage = true;
            let usage = Usage {
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
            };
            events.push(LlmEvent::Usage(usage));
        }
    }
}

/// The block index of a content-block event, defaulting to the first block.
fn index_of(chunk: &Value) -> usize {
    chunk
        .get("index")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(0)
}

/// Find the earliest blank-line frame separator.
///
/// Returns (event_end, frame_end): the event bytes end just before the blank
/// line. Incomplete separators at the tail stay buffered.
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

/// Map the API stop_reason string onto the native enum.
fn map_stop_reason(reason: &str) -> FinishReason {
    match reason {
        "end_turn" | "stop_sequence" | "pause_turn" => FinishReason::Stop,
        "max_tokens" => FinishReason::Length,
        "tool_use" => FinishReason::ToolCalls,
        "refusal" => FinishReason::ContentFilter,
        _ => FinishReason::Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_llm::LlmEvent;

    #[test]
    fn text_deltas_are_streamed_and_assembled() {
        const STREAM: &str = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":25,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\", world\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":12}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );

        let mut state = SseState::new();
        let events = state.feed(STREAM.as_bytes());

        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                LlmEvent::TextDelta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["Hello", ", world"]);
        assert!(events
            .iter()
            .any(|event| matches!(event, LlmEvent::Done(FinishReason::Stop))));
        assert!(state.is_done());

        let reply = state.into_reply();
        assert_eq!(reply.text, "Hello, world");
        assert_eq!(reply.reasoning, "");
        assert_eq!(reply.finish_reason, FinishReason::Stop);
        assert!(reply.tool_calls.is_empty());
    }

    #[test]
    fn streamed_tool_input_json_fragments_are_reassembled() {
        const STREAM: &str = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":25,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"get_weather\",\"input\":{}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"city\\\":\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"Paris\\\"}\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":20}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );

        let mut state = SseState::new();
        let events = state.feed(STREAM.as_bytes());

        let started: Vec<&LlmEvent> = events
            .iter()
            .filter(|event| matches!(event, LlmEvent::ToolCallStarted { .. }))
            .collect();
        assert_eq!(started.len(), 1, "tool_use must be announced exactly once");
        match started[0] {
            LlmEvent::ToolCallStarted { index, id, name } => {
                assert_eq!(*index, 1);
                assert_eq!(id, "toolu_1");
                assert_eq!(name, "get_weather");
            }
            _ => unreachable!(),
        }

        let mut arguments = String::new();
        for event in &events {
            if let LlmEvent::ToolCallArgsDelta { index, delta } = event {
                assert_eq!(*index, 1);
                arguments.push_str(delta);
            }
        }
        assert_eq!(arguments, "{\"city\":\"Paris\"}");

        let reply = state.into_reply();
        assert_eq!(reply.finish_reason, FinishReason::ToolCalls);
        assert_eq!(reply.tool_calls.len(), 1);
        assert_eq!(reply.tool_calls[0].id, "toolu_1");
        assert_eq!(reply.tool_calls[0].name, "get_weather");
        assert_eq!(reply.tool_calls[0].arguments, "{\"city\":\"Paris\"}");
    }

    #[test]
    fn stop_reason_and_usage_are_mapped() {
        const STREAM: &str = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":25,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"short\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":89}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );

        let mut state = SseState::new();
        let events = state.feed(STREAM.as_bytes());

        assert_eq!(
            state.usage(),
            Some(Usage {
                input_tokens: 25,
                output_tokens: 89
            })
        );
        assert!(events.iter().any(|event| matches!(
            event,
            LlmEvent::Usage(usage) if usage.input_tokens == 25 && usage.output_tokens == 89
        )));
        assert!(events
            .iter()
            .any(|event| matches!(event, LlmEvent::Done(FinishReason::Length))));

        let reply = state.into_reply();
        assert_eq!(reply.finish_reason, FinishReason::Length);
        assert_eq!(reply.text, "short");
    }

    #[test]
    fn a_stream_error_event_sets_a_protocol_error() {
        const STREAM: &str = concat!(
            "event: error\n",
            "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"try later\"}}\n\n"
        );

        let mut state = SseState::new();
        let events = state.feed(STREAM.as_bytes());
        assert!(events.is_empty());
        let error = state.take_error().expect("error");
        assert!(error.to_string().contains("overloaded_error"));
        assert!(error.to_string().contains("try later"));
    }

    #[test]
    fn frames_split_across_byte_boundaries_are_tolerated() {
        const STREAM: &str = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":25,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );

        let mut state = SseState::new();
        let mut events = Vec::new();
        for byte in STREAM.as_bytes() {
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
    }
}
