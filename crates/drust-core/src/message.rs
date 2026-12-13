//! 原生消息模型。
//!
//! `Message` 是模型唯一看见和产出的东西。这里的形状由会话 schema 冻结：role、
//! part kind 与 source 判别式都是闭集，未知 role/source 会直接反序列化失败，而不是
//! 让一个来路不明的值悄悄流过。
//!
//! 不负责：日志封装、模型协议转换、消息持久化。

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::ids::{CallId, MessageId};

/// 从对话记录的角度看，这条消息是谁写的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// 会话级 system prompt 块。
    System,
    /// 人类输入（或目标驱动的合成输入）。
    User,
    /// 模型输出。
    Assistant,
    /// 工具结果。
    Tool,
    /// harness 注入的能力/工具通知。
    Developer,
}

impl Role {
    /// 线上字符串形式。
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

/// 支持的内联图片媒体类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaType {
    /// PNG 图片，线上值 `image/png`。
    #[serde(rename = "image/png")]
    Png,
    /// JPEG 图片，线上值 `image/jpeg`。
    #[serde(rename = "image/jpeg")]
    Jpeg,
    /// WebP 图片，线上值 `image/webp`。
    #[serde(rename = "image/webp")]
    Webp,
    /// GIF 图片，线上值 `image/gif`。
    #[serde(rename = "image/gif")]
    Gif,
}

impl MediaType {
    /// 线上 MIME 字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            MediaType::Png => "image/png",
            MediaType::Jpeg => "image/jpeg",
            MediaType::Webp => "image/webp",
            MediaType::Gif => "image/gif",
        }
    }
}

/// 内容 part 的类型，不携带载荷。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    /// 纯文本。
    Text,
    /// 模型的推理/思考文本（仅 assistant）。
    Reasoning,
    /// 工具调用请求（仅 assistant）。
    ToolCall,
    /// 内联图片。
    Image,
}

/// 一段消息内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    /// 纯文本。
    Text {
        /// 文本本身。
        text: String,
    },
    /// 推理模型产出的思考文本。
    Reasoning {
        /// 文本本身。
        text: String,
    },
    /// 模型请求的一次工具调用。
    ToolCall {
        /// call ID，与 `tool.call` / `tool.result` 事件共用。
        id: String,
        /// 工具名。
        name: String,
        /// 原始 JSON 参数字符串，保持模型产出时的原文。
        arguments: String,
    },
    /// 内联图片。
    Image {
        /// 绝对路径，或 `sha256:<64hex>` 形式的内容引用。
        attachment: String,
        /// 媒体类型。
        media_type: MediaType,
    },
}

impl Part {
    /// 构造一个文本 part。
    pub fn text(text: impl Into<String>) -> Self {
        Part::Text { text: text.into() }
    }

    /// 类型判别式。
    pub fn kind(&self) -> PartKind {
        match self {
            Part::Text { .. } => PartKind::Text,
            Part::Reasoning { .. } => PartKind::Reasoning,
            Part::ToolCall { .. } => PartKind::ToolCall,
            Part::Image { .. } => PartKind::Image,
        }
    }

    /// 当该 part 携带文本时返回其文本载荷。
    pub fn text_value(&self) -> Option<&str> {
        match self {
            Part::Text { text } | Part::Reasoning { text } => Some(text),
            _ => None,
        }
    }
}

/// 消息的来源。线上以 `kind` 作为判别字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageSource {
    /// 人类输入。
    User,
    /// 模型输出。
    Model {
        /// 产出它的 provider ID。
        provider: String,
        /// 产出它的模型 ID。
        model: String,
    },
    /// 工具结果。
    Tool {
        /// 该结果所回答的调用。
        call_id: String,
    },
    /// system prompt 快照。
    System,
    /// 目标驱动的合成用户输入。
    Goal {
        /// 目标 ID。
        goal_id: String,
        /// 该轮次发生时的目标 revision。
        revision: u32,
        /// 轮次编号。
        round: u32,
    },
    /// 压缩（compaction）摘要。
    Compaction {
        /// 压缩 ID。
        compaction_id: String,
    },
    /// fold 推导出的修复消息（从不写入日志）。
    Repair {
        /// 需要修复的原因。
        reason: String,
    },
    /// 插件插入的消息。
    Plugin {
        /// 插件 ID。
        plugin: String,
    },
}

impl MessageSource {
    /// 构造模型来源。
    pub fn model(provider: impl Into<String>, model: impl Into<String>) -> Self {
        MessageSource::Model {
            provider: provider.into(),
            model: model.into(),
        }
    }

    /// 构造工具结果来源。
    pub fn tool(call_id: impl Into<String>) -> Self {
        MessageSource::Tool {
            call_id: call_id.into(),
        }
    }

    /// 构造修复来源。
    pub fn repair(reason: impl Into<String>) -> Self {
        MessageSource::Repair {
            reason: reason.into(),
        }
    }

    /// 构造插件来源。
    pub fn plugin(plugin: impl Into<String>) -> Self {
        MessageSource::Plugin {
            plugin: plugin.into(),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// 一条原生消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    /// 在会话内唯一。
    pub id: MessageId,
    /// 作者身份。
    pub role: Role,
    /// 内容 part，至少一个。
    pub content: Vec<Part>,
    /// 创建时间，UTC epoch 毫秒；等于所属 envelope 的 `ts`。
    pub created_at: i64,
    /// 仅当 `role = tool` 时设置；等于它回答的 `call_id`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// 工具结果是否代表失败；只对 role = tool 有意义。
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
    /// 来源（provenance）。
    pub source: MessageSource,
}

impl Message {
    /// 校验 schema 规定的 role/part 约束。
    ///
    /// # Errors
    ///
    /// 时间戳为负、内容为空、role 与 part 类型不匹配、tool call 参数不合法，
    /// 或 tool_call_id 与该 role 不匹配时返回 [CoreError::InvalidMessage]。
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

        // role 与 part 类型是一张白名单表：未列出的组合一律拒绝，避免模型
        // 把图片、推理等别处格式的 part 混进不该有的角色里。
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

        // tool call 的三个字段都要能真正使用：id 必须是合法 CallId，
        // name/arguments 不能是空白，否则下游无法路由或解析。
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

        // tool 消息必须能指回一次调用；其他角色不允许带 tool_call_id，
        // 否则日志里会出现语义含糊的“结果找不到请求”。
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

    /// 按顺序拼接所有文本 part。
    pub fn text(&self) -> String {
        let mut out = String::new();
        for part in &self.content {
            if let Part::Text { text } = part {
                out.push_str(text);
            }
        }
        out
    }

    /// 按顺序拼接所有推理 part。
    pub fn reasoning(&self) -> String {
        let mut out = String::new();
        for part in &self.content {
            if let Part::Reasoning { text } = part {
                out.push_str(text);
            }
        }
        out
    }

    /// 本条消息请求的所有工具调用，元素为 (call_id, name, arguments)。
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

    /// 是否至少携带一个工具调用。
    pub fn has_tool_calls(&self) -> bool {
        self.tool_calls().next().is_some()
    }

    /// 构造一条用户消息。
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

    /// 构造一条 system 消息。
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

    /// 用已组装好的 part 构造一条 assistant 消息。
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

    /// 构造一条工具结果消息。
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

    /// fold 为永远没有返回的调用推导出的合成结果消息。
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

    // 用户消息的最小形状：未设置的字段不出现在 JSON 里，往返后完全相等。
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

    // assistant 只能带文本/推理/工具调用，图片 part 必须被 validate 拒绝。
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

    // tool 消息缺少 tool_call_id 时无法指回调用，必须校验失败。
    #[test]
    fn tool_message_requires_call_id() {
        let mut message = Message::tool_result("call_0123456789abcdef", "ok", false, 1);
        message.validate().unwrap();
        message.tool_call_id = None;
        assert!(message.validate().is_err());
    }

    // 修复消息的 ID 是推导的、内容标记为错误，且能通过正常校验。
    #[test]
    fn repair_message_is_derived_and_flagged() {
        let call = CallId::parse("call_0123456789abcdef").unwrap();
        let message = Message::repair_missing_result(&call, 5);
        message.validate().unwrap();
        assert!(message.is_error);
        assert!(message.id.is_repair());
    }

    // source 的 kind 是闭集：未知取值应在反序列化阶段失败。
    #[test]
    fn unknown_source_kind_is_rejected() {
        let json = r#"{"id":"msg_0123456789abcdef","role":"user","content":[{"type":"text","text":"x"}],"created_at":0,"source":{"kind":"telepathy"}}"#;
        assert!(serde_json::from_str::<Message>(json).is_err());
    }
}
