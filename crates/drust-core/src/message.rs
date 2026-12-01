//! The native message model.
//!
//! One `Message` is the only thing a model ever sees or produces. The shapes
//! here are frozen by the session schema: roles, part kinds, and the source
//! discriminator are closed sets, so an unknown role or source kind is a
//! deserialisation error rather than a value that silently flows through.

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::ids::{CallId, MessageId};

/// Who wrote a message, in the transcript sense.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The session-wide system prompt block.
    System,
    /// A human (or goal-driven) input.
    User,
    /// Model output.
    Assistant,
    /// A tool result.
    Tool,
    /// A capability/tooling notice injected by the harness.
    Developer,
}

impl Role {
    /// Wire form.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
            Role::Developer => "developer",
        }
    }
}

/// Supported inline image media types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaType {
    /// `image/png`
    #[serde(rename = "image/png")]
    Png,
    /// `image/jpeg`
    #[serde(rename = "image/jpeg")]
    Jpeg,
    /// `image/webp`
    #[serde(rename = "image/webp")]
    Webp,
    /// `image/gif`
    #[serde(rename = "image/gif")]
    Gif,
}

impl MediaType {
    /// Wire form.
    pub fn as_str(self) -> &'static str {
        match self {
            MediaType::Png => "image/png",
            MediaType::Jpeg => "image/jpeg",
            MediaType::Webp => "image/webp",
            MediaType::Gif => "image/gif",
        }
    }
}

/// The kind of a content part, without its payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    /// Plain text.
    Text,
    /// Model reasoning / thinking text (assistant only).
    Reasoning,
    /// A request to call a tool (assistant only).
    ToolCall,
    /// An inline image.
    Image,
}

/// One piece of message content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    /// Plain text.
    Text {
        /// The text itself.
        text: String,
    },
    /// Reasoning text emitted by a reasoning model.
    Reasoning {
        /// The text itself.
        text: String,
    },
    /// A tool call the model asked for.
    ToolCall {
        /// Call id, shared with `tool.call` / `tool.result`.
        id: String,
        /// Tool name.
        name: String,
        /// Raw JSON argument string, exactly as the model produced it.
        arguments: String,
    },
    /// An inline image.
    Image {
        /// Absolute path or `sha256:<64hex>` content reference.
        attachment: String,
        /// Media type.
        media_type: MediaType,
    },
}

impl Part {
    /// Build a text part.
    pub fn text(text: impl Into<String>) -> Self {
        Part::Text { text: text.into() }
    }

    /// Kind discriminator.
    pub fn kind(&self) -> PartKind {
        match self {
            Part::Text { .. } => PartKind::Text,
            Part::Reasoning { .. } => PartKind::Reasoning,
            Part::ToolCall { .. } => PartKind::ToolCall,
            Part::Image { .. } => PartKind::Image,
        }
    }

    /// The text payload, when this part carries one.
    pub fn text_value(&self) -> Option<&str> {
        match self {
            Part::Text { text } | Part::Reasoning { text } => Some(text),
            _ => None,
        }
    }
}

/// Where a message came from. `kind` is the discriminator on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageSource {
    /// Human input.
    User,
    /// Model output.
    Model {
        /// Provider id that produced it.
        provider: String,
        /// Model id that produced it.
        model: String,
    },
    /// A tool result.
    Tool {
        /// The call this result answers.
        call_id: String,
    },
    /// A system prompt snapshot.
    System,
    /// A goal-driven user input.
    Goal {
        /// Goal id.
        goal_id: String,
        /// Goal revision at the time of the round.
        revision: u32,
        /// Round number.
        round: u32,
    },
    /// A compaction summary.
    Compaction {
        /// Compaction id.
        compaction_id: String,
    },
    /// A fold-derived repair message (never recorded in the log).
    Repair {
        /// Why the repair was needed.
        reason: String,
    },
    /// A message inserted by a plugin.
    Plugin {
        /// Plugin id.
        plugin: String,
    },
}

impl MessageSource {
    /// Model source.
    pub fn model(provider: impl Into<String>, model: impl Into<String>) -> Self {
        MessageSource::Model {
            provider: provider.into(),
            model: model.into(),
        }
    }

    /// Tool-result source.
    pub fn tool(call_id: impl Into<String>) -> Self {
        MessageSource::Tool {
            call_id: call_id.into(),
        }
    }

    /// Repair source.
    pub fn repair(reason: impl Into<String>) -> Self {
        MessageSource::Repair {
            reason: reason.into(),
        }
    }

    /// Plugin source.
    pub fn plugin(plugin: impl Into<String>) -> Self {
        MessageSource::Plugin {
            plugin: plugin.into(),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One native message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    /// Unique within the session.
    pub id: MessageId,
    /// Who wrote it.
    pub role: Role,
    /// Content parts, at least one.
    pub content: Vec<Part>,
    /// Creation time, UTC epoch milliseconds. Equal to the envelope `ts`.
    pub created_at: i64,
    /// Set on `role = tool` only; equals the `call_id` it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Whether a tool result represents a failure. Only meaningful for tools.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
    /// Provenance.
    pub source: MessageSource,
}

impl Message {
    /// Validate the role/part constraints of the schema.
    pub fn validate(&self) -> Result<()> {
        let fail = |reason: String| CoreError::InvalidMessage {
            id: self.id.as_str().to_string(),
            reason,
        };

        if self.created_at < 0 {
            return Err(fail("created_at must be >= 0".to_string()));
        }
        if self.content.is_empty() {
            return Err(fail("content must have at least one part".to_string()));
        }

        for part in &self.content {
            match (self.role, part.kind()) {
                (_, PartKind::Text) => {}
                (Role::Assistant, PartKind::Reasoning) => {}
                (Role::Assistant, PartKind::ToolCall) => {}
                (Role::User | Role::Tool, PartKind::Image) => {}
                (role, kind) => {
                    return Err(fail(format!(
                        "role {} does not allow {:?} parts",
                        role.as_str(),
                        kind
                    )))
                }
            }
        }

        for part in &self.content {
            if let Part::ToolCall {
                id,
                name,
                arguments,
            } = part
            {
                CallId::parse(id).map_err(|err| fail(err.to_string()))?;
                if name.trim().is_empty() {
                    return Err(fail("tool call name must not be empty".to_string()));
                }
                if arguments.trim().is_empty() {
                    return Err(fail("tool call arguments must not be empty".to_string()));
                }
            }
        }

        match self.role {
            Role::Tool => {
                let call_id = self
                    .tool_call_id
                    .as_deref()
                    .ok_or_else(|| fail("role tool requires tool_call_id".to_string()))?;
                if CallId::parse(call_id).is_err() {
                    return Err(fail(format!("tool_call_id {call_id:?} is not a call id")));
                }
            }
            _ => {
                if self.tool_call_id.is_some() {
                    return Err(fail(format!(
                        "role {} must not set tool_call_id",
                        self.role.as_str()
                    )));
                }
            }
        }

        Ok(())
    }

    /// Concatenated text parts, in order.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for part in &self.content {
            if let Part::Text { text } = part {
                out.push_str(text);
            }
        }
        out
    }

    /// Concatenated reasoning parts, in order.
    pub fn reasoning(&self) -> String {
        let mut out = String::new();
        for part in &self.content {
            if let Part::Reasoning { text } = part {
                out.push_str(text);
            }
        }
        out
    }

    /// Tool calls this message requested.
    pub fn tool_calls(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.content.iter().filter_map(|part| match part {
            Part::ToolCall {
                id,
                name,
                arguments,
            } => Some((id.as_str(), name.as_str(), arguments.as_str())),
            _ => None,
        })
    }

    /// True when the message carries at least one tool call.
    pub fn has_tool_calls(&self) -> bool {
        self.tool_calls().next().is_some()
    }

    /// Build a user message.
    pub fn user(text: impl Into<String>, created_at: i64, source: MessageSource) -> Self {
        Self {
            id: MessageId::new(),
            role: Role::User,
            content: vec![Part::text(text)],
            created_at,
            tool_call_id: None,
            is_error: false,
            source,
        }
    }

    /// Build a system message.
    pub fn system(text: impl Into<String>, created_at: i64) -> Self {
        Self {
            id: MessageId::new(),
            role: Role::System,
            content: vec![Part::text(text)],
            created_at,
            tool_call_id: None,
            is_error: false,
            source: MessageSource::System,
        }
    }

    /// Build an assistant message from already-assembled parts.
    pub fn assistant(parts: Vec<Part>, created_at: i64, source: MessageSource) -> Self {
        Self {
            id: MessageId::new(),
            role: Role::Assistant,
            content: parts,
            created_at,
            tool_call_id: None,
            is_error: false,
            source,
        }
    }

    /// Build a tool result message.
    pub fn tool_result(
        call_id: impl Into<String>,
        text: impl Into<String>,
        is_error: bool,
        created_at: i64,
    ) -> Self {
        let call_id = call_id.into();
        Self {
            id: MessageId::new(),
            role: Role::Tool,
            content: vec![Part::text(text)],
            created_at,
            tool_call_id: Some(call_id.clone()),
            is_error,
            source: MessageSource::tool(call_id),
        }
    }

    /// The synthetic result the fold derives for a call that never returned.
    pub fn repair_missing_result(call_id: &CallId, created_at: i64) -> Self {
        Self {
            id: MessageId::missing_for(call_id),
            role: Role::Tool,
            content: vec![Part::text(
                "tool result was never recorded: the turn stopped before the tool finished",
            )],
            created_at,
            tool_call_id: Some(call_id.as_str().to_string()),
            is_error: true,
            source: MessageSource::repair("missing-tool-result"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_message_round_trips() {
        let message = Message::user("hello", 1_700_000_000_000, MessageSource::User);
        message.validate().unwrap();
        let json = serde_json::to_string(&message).unwrap();
        assert!(json.contains("\"role\":\"user\""));
        assert!(json.contains("\"kind\":\"user\""));
        assert!(!json.contains("tool_call_id"));
        assert!(!json.contains("is_error"));
        let back: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(back, message);
    }

    #[test]
    fn assistant_rejects_tool_result_parts() {
        let message = Message {
            id: MessageId::new(),
            role: Role::Assistant,
            content: vec![Part::Image {
                attachment: "/tmp/a.png".into(),
                media_type: MediaType::Png,
            }],
            created_at: 1,
            tool_call_id: None,
            is_error: false,
            source: MessageSource::model("p", "m"),
        };
        assert!(message.validate().is_err());
    }

    #[test]
    fn tool_message_requires_call_id() {
        let mut message = Message::tool_result("call_0123456789abcdef", "ok", false, 1);
        message.validate().unwrap();
        message.tool_call_id = None;
        assert!(message.validate().is_err());
    }

    #[test]
    fn repair_message_is_derived_and_flagged() {
        let call = CallId::parse("call_0123456789abcdef").unwrap();
        let message = Message::repair_missing_result(&call, 5);
        message.validate().unwrap();
        assert!(message.is_error);
        assert!(message.id.is_repair());
    }

    #[test]
    fn unknown_source_kind_is_rejected() {
        let json = r#"{"id":"msg_0123456789abcdef","role":"user","content":[{"type":"text","text":"x"}],"created_at":0,"source":{"kind":"telepathy"}}"#;
        assert!(serde_json::from_str::<Message>(json).is_err());
    }
}
