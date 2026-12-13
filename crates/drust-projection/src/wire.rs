//! transcript 投影的 JSON wire 结构。
//!
//! [`drust_core::Message`] 的序列化结果是存储形态（snake_case 字段名与
//! snake_case part 标签），刻意不是 UI 消费的形态。这里用镜像结构固定 camelCase
//! 契约，让存储 schema 与渲染 schema 相互独立。不负责投影内容本身（见 `builtin`）；
//! 字段改名与 `skip_serializing_if` 条件都属于前端可见契约，改动即破坏兼容。

use drust_core::{Message, MessageSource, Part};
use serde::Serialize;

/// 一条渲染后的消息。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WireMessage<'a> {
    id: &'a str,
    role: &'a str,
    parts: Vec<WirePart<'a>>,
    created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
    #[serde(skip_serializing_if = "is_false")]
    is_error: bool,
    source: WireSource<'a>,
}

impl<'a> From<&'a Message> for WireMessage<'a> {
    fn from(message: &'a Message) -> Self {
        Self {
            id: message.id.as_str(),
            role: message.role.as_str(),
            parts: message.content.iter().map(WirePart::from).collect(),
            created_at: message.created_at,
            tool_call_id: message.tool_call_id.as_deref(),
            is_error: message.is_error,
            source: WireSource::from(&message.source),
        }
    }
}

/// 一个渲染后的内容分片。
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(crate) enum WirePart<'a> {
    Text {
        text: &'a str,
    },
    Reasoning {
        text: &'a str,
    },
    ToolCall {
        id: &'a str,
        name: &'a str,
        arguments: &'a str,
    },
    Image {
        attachment: &'a str,
        #[serde(rename = "mediaType")]
        media_type: &'a str,
    },
}

impl<'a> From<&'a Part> for WirePart<'a> {
    fn from(part: &'a Part) -> Self {
        match part {
            Part::Text { text } => Self::Text { text },
            Part::Reasoning { text } => Self::Reasoning { text },
            Part::ToolCall {
                id,
                name,
                arguments,
            } => Self::ToolCall {
                id,
                name,
                arguments,
            },
            Part::Image {
                attachment,
                media_type,
            } => Self::Image {
                attachment: attachment.as_str(),
                media_type: media_type.as_str(),
            },
        }
    }
}

/// 一条渲染后的消息来源。
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum WireSource<'a> {
    User,
    Model {
        provider: &'a str,
        model: &'a str,
    },
    Tool {
        #[serde(rename = "callId")]
        call_id: &'a str,
    },
    System,
    Goal {
        #[serde(rename = "goalId")]
        goal_id: &'a str,
        revision: u32,
        round: u32,
    },
    Compaction {
        #[serde(rename = "compactionId")]
        compaction_id: &'a str,
    },
    Repair {
        reason: &'a str,
    },
    Plugin {
        plugin: &'a str,
    },
}

impl<'a> From<&'a MessageSource> for WireSource<'a> {
    fn from(source: &'a MessageSource) -> Self {
        match source {
            MessageSource::User => Self::User,
            MessageSource::Model { provider, model } => Self::Model {
                provider: provider.as_str(),
                model: model.as_str(),
            },
            MessageSource::Tool { call_id } => Self::Tool {
                call_id: call_id.as_str(),
            },
            MessageSource::System => Self::System,
            MessageSource::Goal {
                goal_id,
                revision,
                round,
            } => Self::Goal {
                goal_id: goal_id.as_str(),
                revision: *revision,
                round: *round,
            },
            MessageSource::Compaction { compaction_id } => Self::Compaction {
                compaction_id: compaction_id.as_str(),
            },
            MessageSource::Repair { reason } => Self::Repair {
                reason: reason.as_str(),
            },
            MessageSource::Plugin { plugin } => Self::Plugin { plugin },
        }
    }
}

// serde 辅助：`is_error` 为 false 时省略该字段，避免前端收到无意义的 false。
fn is_false(value: &bool) -> bool {
    !*value
}
