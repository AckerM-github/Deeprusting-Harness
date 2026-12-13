//! Anthropic Messages SSE 流的纯增量解析器。
//!
//! 流是按事件类型组织的：message_start → 每个块一条 content_block_start 加若干
//! content_block_delta → message_delta（含 stop_reason 与输出 token 数）→ message_stop。
//! `SseState` 刻意不做 IO：响应字节进，`LlmEvent` 出，流结束时可以取走装配好的 `ModelReply`。

use std::collections::BTreeMap;

use drust_llm::{LlmError, LlmEvent, ModelReply, ToolCall, Usage};
use drust_session::FinishReason;
use serde_json::Value;

/// 一个 tool_use 块的输入 JSON 流式到达期间的累积状态。
#[derive(Debug, Default)]
struct PartialToolCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

/// 一次 Messages API 调用的增量 SSE 解析器与回复装配器。
#[derive(Debug, Default)]
pub struct SseState {
    buffer: Vec<u8>,
    text: String,
    reasoning: String,
    // 按 content block index 排序，输出顺序确定而不依赖到达顺序。
    tool_calls: BTreeMap<usize, PartialToolCall>,
    finish_reason: Option<FinishReason>,
    input_tokens: u64,
    output_tokens: u64,
    saw_usage: bool,
    done: bool,
    error: Option<LlmError>,
}

impl SseState {
    /// 全新的解析器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 目前已装配的助手文本。
    pub fn text(&self) -> &str {
        &self.text
    }

    /// 目前已装配的推理文本。
    pub fn reasoning(&self) -> &str {
        &self.reasoning
    }

    /// 目前已装配的结束原因；事件未报告前默认为 Stop。
    pub fn finish_reason(&self) -> FinishReason {
        self.finish_reason.unwrap_or(FinishReason::Stop)
    }

    /// 目前已报告的 token 用量；只有 message_delta 带来输出 token 后才有值。
    pub fn usage(&self) -> Option<Usage> {
        self.saw_usage.then_some(Usage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
        })
    }

    /// 收到 message_stop 后为 true。
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// 取出解析器遇到的第一个协议或解码错误（若有）。
    pub fn take_error(&mut self) -> Option<LlmError> {
        self.error.take()
    }

    /// 喂入原始响应字节，返回本块凑齐的所有事件。
    ///
    /// 事件分帧跨调用缓冲，因此一个 SSE 帧可以被任意切分到多个网络块里。
    /// 出错或收到 message_stop 后不再解析剩余字节。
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

    /// 消费解析器，取出装配好的工具调用、结束原因与用量。
    pub fn finish(mut self) -> (Vec<ToolCall>, FinishReason, Option<Usage>) {
        let finish_reason = self.finish_reason();
        let tool_calls = self.take_tool_calls();
        (tool_calls, finish_reason, self.usage())
    }

    /// 消费解析器，产出完整的 ModelReply。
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

    /// 把部分调用排空成最终形式，按 content block index 排序。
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

    /// 解析一个完整的 SSE 帧（只取 data 行）并分发。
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

    /// 把一个解码后的流事件折叠进累积状态。
    fn handle_chunk(&mut self, chunk: &Value, events: &mut Vec<LlmEvent>) {
        match chunk.get("type").and_then(Value::as_str) {
            // message_start 只携带输入 token 数，输出 token 数在 message_delta 才完整。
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
            // 流内错误事件：保留第一个错误，后续错误不覆盖。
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

    /// content_block_start：宣告 tool_use 块；text/thinking 块的 start 无需处理。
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

    /// content_block_delta：文本、thinking，或 tool_use 输入 JSON 的片段。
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
            // signature_delta 与未知 delta 类型不携带可见文本，直接忽略。
            Some(_) | None => {}
        }
    }

    /// message_delta：结束原因与输出 token 数。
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

/// content-block 事件的块下标；缺失时默认第 0 块。
fn index_of(chunk: &Value) -> usize {
    chunk
        .get("index")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(0)
}

/// 找到最早的 SSE 分帧空行。
///
/// 返回 `(event_end, frame_end)`：事件字节在空行之前结束。尾部不完整的分隔符继续缓冲。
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

/// 把 API 的 `stop_reason` 字符串映射成原生枚举。
///
/// 未知值保守地归为 Stop：结束原因只影响展示，不应让整轮失败。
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

    // 文本增量按序流式发出，结束时拼成完整回复。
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

    // 流式 tool_use 输入片段拼回完整 JSON，只宣告一次。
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

    // stop_reason 与 usage 正确映射：max_tokens → Length。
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

    // 流内 error 事件转成协议错误，不让调用方拿到半截回复。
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

    // 逐字节喂入也能正确分帧。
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
