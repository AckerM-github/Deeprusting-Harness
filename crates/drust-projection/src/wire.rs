//! JSON wire shapes for the transcript projection.
//!
//! [drust_core::Message] serializes in its storage shape -- snake_case field
//! names and snake_case part tags -- which is deliberately not the shape a UI
//! consumes. These mirror structs pin the camelCase contract instead, so the
//! storage schema and the rendering schema stay independent.

use drust_core::{Message, MessageSource, Part};
use serde::Serialize;

/// One rendered message.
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

/// One rendered content part.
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

/// One rendered message source.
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

fn is_false(value: &bool) -> bool {
    !*value
}
