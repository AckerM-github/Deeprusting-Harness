//! 把原生消息模型映射成 Anthropic Messages API 的请求。
//!
//! 与 OpenAI 线上的形状差异：system prompt 是顶层字段，assistant 的工具调用是 tool_use
//! 内容块，工具结果是下一条 user 消息里的 tool_result 块。所有转换都收在这里，
//! 共享的 Message 模型因此保持厂商中立。

use drust_core::{Message, Part, Role};
use drust_llm::ModelRequest;
use serde_json::{json, Value};

/// API 要求必须给 max_tokens；请求未指定时用这个值托底。
pub const DEFAULT_MAX_TOKENS: u32 = 4096;

/// 构造流式 Messages API 请求的 JSON 体。
pub fn build_body(request: &ModelRequest) -> Value {
    let mut system: Vec<String> = Vec::new();
    if let Some(text) = request.system.as_deref() {
        if !text.trim().is_empty() {
            system.push(text.to_string());
        }
    }

    // 原生模型里的 system/developer 消息也并进顶层 system 字段，其余按角色转成块。
    let mut messages: Vec<Value> = Vec::new();
    for message in &request.messages {
        match message.role {
            Role::System | Role::Developer => {
                let text = message.text();
                if !text.trim().is_empty() {
                    system.push(text.to_string());
                }
            }
            Role::User => push_blocks(&mut messages, "user", user_blocks(&message.content)),
            Role::Assistant => push_blocks(
                &mut messages,
                "assistant",
                assistant_blocks(&message.content),
            ),
            Role::Tool => push_blocks(&mut messages, "user", vec![tool_result_block(message)]),
        }
    }

    let mut body = json!({
        "model": request.model,
        "max_tokens": request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
        "stream": true,
        "messages": messages,
    });
    if !system.is_empty() {
        body["system"] = json!(system.join("\n\n"));
    }
    if let Some(temperature) = request.temperature {
        body["temperature"] = json!(temperature);
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": &tool.name,
                    "description": &tool.description,
                    "input_schema": &tool.parameters,
                })
            })
            .collect();
        body["tools"] = Value::Array(tools);
    }
    body
}

/// user 消息的文本块。
fn user_blocks(content: &[Part]) -> Vec<Value> {
    let mut blocks = Vec::new();
    for part in content {
        match part {
            Part::Text { text } => {
                if !text.trim().is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
            }
            // 图片与推理不回传：图片需要 base64 source，而原生模型只按 attachment id
            // 引用；thinking 块缺少签名也无法回放。
            Part::Reasoning { .. } | Part::Image { .. } => {}
            Part::ToolCall { .. } => {}
        }
    }
    blocks
}

/// assistant 消息的文本块与 tool_use 块。
fn assistant_blocks(content: &[Part]) -> Vec<Value> {
    let mut blocks = Vec::new();
    for part in content {
        match part {
            Part::Text { text } => {
                if !text.trim().is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
            }
            Part::ToolCall {
                id,
                name,
                arguments,
            } => {
                blocks.push(json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": parse_arguments(arguments),
                }));
            }
            Part::Reasoning { .. } | Part::Image { .. } => {}
        }
    }
    blocks
}

/// 工具结果作为 tool_result 块挂在 user 消息上。
fn tool_result_block(message: &Message) -> Value {
    json!({
        "type": "tool_result",
        "tool_use_id": message.tool_call_id.as_deref().unwrap_or_default(),
        "content": message.text(),
        "is_error": message.is_error,
    })
}

/// 把工具调用参数串解析成 API 期望的 JSON 对象；不是合法 JSON 时包一层 `arguments` 字段以免丢内容。
fn parse_arguments(arguments: &str) -> Value {
    if arguments.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(arguments).unwrap_or_else(|_| json!({"arguments": arguments}))
}

/// 把块追加成一条消息；与相邻同角色消息合并。
///
/// API 要求角色交替，而原生日志里可能连续出现两条 user 回合（例如修复之后）。
fn push_blocks(messages: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut() {
        if last.get("role").and_then(Value::as_str) == Some(role) {
            if let Some(content) = last.get_mut("content").and_then(Value::as_array_mut) {
                content.extend(blocks);
                return;
            }
        }
    }
    messages.push(json!({"role": role, "content": blocks}));
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_core::MessageSource;
    use drust_llm::ToolSpec;

    fn request(messages: Vec<Message>) -> ModelRequest {
        ModelRequest {
            model: "claude-test".to_string(),
            system: Some("be brief".to_string()),
            messages,
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
        }
    }

    // system 是顶层字段，默认 max_tokens 与 stream=true 生效。
    #[test]
    fn the_system_prompt_is_a_top_level_field() {
        let request = request(vec![Message::user("hi", 0, MessageSource::User)]);
        let body = build_body(&request);
        assert_eq!(body["system"], "be brief");
        assert_eq!(body["model"], "claude-test");
        assert_eq!(body["max_tokens"], DEFAULT_MAX_TOKENS);
        assert_eq!(body["stream"], true);
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"][0]["type"], "text");
        assert_eq!(body["messages"][0]["content"][0]["text"], "hi");
    }

    // assistant 的工具调用转成 tool_use 块，参数解析成 input 对象。
    #[test]
    fn assistant_tool_calls_become_tool_use_blocks() {
        let message = Message::assistant(
            vec![
                Part::text("looking"),
                Part::ToolCall {
                    id: "toolu_1".to_string(),
                    name: "get_weather".to_string(),
                    arguments: r#"{"city":"Paris"}"#.to_string(),
                },
            ],
            0,
            MessageSource::Model {
                provider: "anthropic".to_string(),
                model: "claude-test".to_string(),
            },
        );
        let body = build_body(&request(vec![message]));
        let blocks = &body["messages"][0]["content"];
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[1]["type"], "tool_use");
        assert_eq!(blocks[1]["id"], "toolu_1");
        assert_eq!(blocks[1]["name"], "get_weather");
        assert_eq!(blocks[1]["input"]["city"], "Paris");
    }

    // 工具结果转成 user 消息里的 tool_result 块，并带上 tool_use_id。
    #[test]
    fn a_tool_result_is_a_user_message_with_a_tool_result_block() {
        let assistant = Message::assistant(
            vec![Part::text("checking")],
            0,
            MessageSource::Model {
                provider: "anthropic".to_string(),
                model: "claude-test".to_string(),
            },
        );
        let tool = Message::tool_result("toolu_1", "sunny", false, 0);
        let body = build_body(&request(vec![
            Message::user("weather?", 0, MessageSource::User),
            assistant,
            tool,
        ]));
        let message = &body["messages"][2];
        assert_eq!(message["role"], "user");
        assert_eq!(message["content"][0]["type"], "tool_result");
        assert_eq!(message["content"][0]["tool_use_id"], "toolu_1");
        assert_eq!(message["content"][0]["content"], "sunny");
        assert_eq!(message["content"][0]["is_error"], false);
    }

    // 连续同角色消息合并，满足 API 的交替要求。
    #[test]
    fn consecutive_same_role_messages_are_merged() {
        let body = build_body(&request(vec![
            Message::user("one", 0, MessageSource::User),
            Message::user("two", 0, MessageSource::User),
        ]));
        let messages = body["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["content"].as_array().expect("blocks").len(), 2);
    }

    // 工具的 parameters 直接作为 input_schema。
    #[test]
    fn tools_use_their_parameters_as_input_schema() {
        let mut request = request(vec![Message::user("hi", 0, MessageSource::User)]);
        request.tools = vec![ToolSpec {
            name: "get_weather".to_string(),
            description: "weather".to_string(),
            parameters: json!({"type": "object"}),
        }];
        let body = build_body(&request);
        assert_eq!(body["tools"][0]["name"], "get_weather");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    }
}
