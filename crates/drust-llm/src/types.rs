//! 跨越模型边界的值。
//!
//! 这些类型只描述“一次模型调用”的输入、输出与流式增量，不涉及 HTTP、重试或
//! 供应商编码；会话侧的 `FinishReason` 与 `Message` 在这里被复用，保证边界
//! 两侧看到的是同一套语义。

use serde::{Deserialize, Serialize};

use drust_core::Message;
use drust_session::FinishReason;

/// provider 为一次调用上报的 token 用量。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// 本次调用计费的输入 token 数。
    pub input_tokens: u64,
    /// 本次调用计费的输出 token 数。
    pub output_tokens: u64,
}

/// 模型可调用的工具，采用与 provider 无关的形式。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// 工具在 harness 中注册的名字。
    pub name: String,
    /// 展示给模型的人类可读描述。
    pub description: String,
    /// 描述参数结构的 JSON Schema。
    pub parameters: serde_json::Value,
}

/// 一次模型调用：完整对话上下文加采样参数。
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequest {
    /// 要调用的模型 ID。
    pub model: String,
    /// 可选 system prompt，上线时拼接在 `messages` 之前。
    pub system: Option<String>,
    /// 到目前为止的对话。
    pub messages: Vec<Message>,
    /// 提供给模型的工具。
    pub tools: Vec<ToolSpec>,
    /// 采样温度。
    pub temperature: Option<f32>,
    /// 输出 token 上限。
    pub max_tokens: Option<u32>,
}

/// 模型请求的一次工具调用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// provider 分配的 call ID，随工具结果回传。
    pub id: String,
    /// 工具名。
    pub name: String,
    /// 原始 JSON 参数字符串，保持模型产出时的原文。
    pub arguments: String,
}

/// 一次模型调用组装完成后的结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ModelReply {
    /// 拼接后的 assistant 文本。
    pub text: String,
    /// 拼接后的推理文本（模型暴露时才有内容）。
    pub reasoning: String,
    /// 模型请求的工具调用，按 provider 给出的顺序。
    pub tool_calls: Vec<ToolCall>,
    /// 生成停止的原因。
    pub finish_reason: FinishReason,
    /// token 用量（provider 上报时才有）。
    pub usage: Option<Usage>,
}

/// 回复组装期间流式推送的一次增量更新。
#[derive(Debug, Clone, PartialEq)]
pub enum LlmEvent {
    /// assistant 文本的一个片段。
    TextDelta(String),
    /// 推理文本的一个片段。
    ReasoningDelta(String),
    /// 在 `index` 处开始了一次新的工具调用。
    ToolCallStarted {
        /// 该调用在一条 assistant 消息内的 provider 索引。
        index: usize,
        /// call ID（provider 尚未发送时为空）。
        id: String,
        /// 工具名（provider 尚未发送时为空）。
        name: String,
    },
    /// `index` 处调用的 JSON 参数字符串片段。
    ToolCallArgsDelta {
        /// 该调用在一条 assistant 消息内的 provider 索引。
        index: usize,
        /// 原始 JSON 片段。
        delta: String,
    },
    /// 本次调用的 token 用量。
    Usage(Usage),
    /// 生成以该原因结束。
    Done(FinishReason),
}
