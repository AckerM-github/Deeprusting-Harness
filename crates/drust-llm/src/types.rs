//! Values that cross the model boundary.

use serde::{Deserialize, Serialize};

use drust_core::Message;
use drust_session::FinishReason;

/// Token usage reported by a provider for one call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Prompt tokens billed for this call.
    pub input_tokens: u64,
    /// Completion tokens billed for this call.
    pub output_tokens: u64,
}

/// A tool the model may call, in provider-neutral form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Tool name as registered in the harness.
    pub name: String,
    /// Human-readable description shown to the model.
    pub description: String,
    /// JSON Schema describing the arguments.
    pub parameters: serde_json::Value,
}

/// One model call: the whole conversation context plus sampling options.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequest {
    /// Model id to call.
    pub model: String,
    /// Optional system prompt, prepended to `messages` on the wire.
    pub system: Option<String>,
    /// Conversation so far.
    pub messages: Vec<Message>,
    /// Tools offered to the model.
    pub tools: Vec<ToolSpec>,
    /// Sampling temperature.
    pub temperature: Option<f32>,
    /// Completion token cap.
    pub max_tokens: Option<u32>,
}

/// A tool call requested by the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// Provider-assigned call id, echoed back with the tool result.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Raw JSON argument string, exactly as the model produced it.
    pub arguments: String,
}

/// The fully assembled result of one model call.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelReply {
    /// Concatenated assistant text.
    pub text: String,
    /// Concatenated reasoning text, when the model exposes it.
    pub reasoning: String,
    /// Tool calls the model requested, in provider order.
    pub tool_calls: Vec<ToolCall>,
    /// Why generation stopped.
    pub finish_reason: FinishReason,
    /// Token usage, when the provider reported it.
    pub usage: Option<Usage>,
}

/// One incremental update streamed while a model reply is assembled.
#[derive(Debug, Clone, PartialEq)]
pub enum LlmEvent {
    /// A fragment of assistant text.
    TextDelta(String),
    /// A fragment of reasoning text.
    ReasoningDelta(String),
    /// A new tool call began at `index`.
    ToolCallStarted {
        /// Provider index of the call inside one assistant message.
        index: usize,
        /// Call id (empty until the provider sends it).
        id: String,
        /// Tool name (empty until the provider sends it).
        name: String,
    },
    /// A fragment of the JSON argument string for the call at `index`.
    ToolCallArgsDelta {
        /// Provider index of the call inside one assistant message.
        index: usize,
        /// Raw JSON fragment.
        delta: String,
    },
    /// Token usage for the call.
    Usage(Usage),
    /// Generation ended with this reason.
    Done(FinishReason),
}
