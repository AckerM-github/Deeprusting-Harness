//! 请求体构造：把 [`drust_llm::ModelRequest`] 映射成 JSON。
//!
//! 纯函数、无副作用，因此可以在测试里断言精确的线上形状；不负责发送或解析响应。

use drust_core::{Message, MessageSource, Part, Role};
use drust_llm::{ModelRequest, ToolSpec};
use serde_json::{json, Map, Value};

/// 构造 chat-completions 请求的 JSON 体。
///
/// 纯函数、无副作用，因此可以在测试里断言精确的线上形状。
pub fn build_body(request: &ModelRequest, stream: bool) -> Value {
    let mut messages: Vec<Value> = Vec::with_capacity(request.messages.len() + 1);
    // 系统提示是聊天协议里的一条 system 消息；空白系统提示不发送。
    if let Some(system) = request.system.as_deref() {
        let system = system.trim();
        if !system.is_empty() {
            messages.push(json!({ "role": "system", "content": system }));
        }
    }
    for message in &request.messages {
        messages.push(map_message(message));
    }

    let mut body = Map::new();
    body.insert("model".into(), Value::String(request.model.clone()));
    body.insert("messages".into(), Value::Array(messages));
    body.insert("stream".into(), Value::Bool(stream));
    // 流式请求要求最后一块带上 usage，否则拿不到 token 账目。
    if stream {
        body.insert("stream_options".into(), json!({ "include_usage": true }));
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request.tools.iter().map(map_tool).collect();
        body.insert("tools".into(), Value::Array(tools));
        body.insert("tool_choice".into(), Value::String("auto".into()));
    }
    if let Some(temperature) = request.temperature {
        // 用 from_f64 过滤 NaN/Infinity：JSON 无法表示它们，直接省略比写坏请求安全。
        if let Some(number) = serde_json::Number::from_f64(f64::from(temperature)) {
            body.insert("temperature".into(), Value::Number(number));
        }
    }
    if let Some(max_tokens) = request.max_tokens {
        body.insert("max_tokens".into(), json!(max_tokens));
    }
    Value::Object(body)
}

/// 把一条原生工具定义映射成 OpenAI 的 tool 形状。
fn map_tool(tool: &ToolSpec) -> Value {
    let mut function = Map::new();
    function.insert("name".into(), Value::String(tool.name.clone()));
    function.insert(
        "description".into(),
        Value::String(tool.description.clone()),
    );
    function.insert("parameters".into(), tool.parameters.clone());
    json!({ "type": "function", "function": Value::Object(function) })
}

/// 把一条原生消息映射成 OpenAI 的 message 形状。
///
/// 推理部分永不回传：它只是本地对话记录的副产物。
pub fn map_message(message: &Message) -> Value {
    let mut object = Map::new();
    object.insert(
        "role".into(),
        Value::String(message.role.as_str().to_string()),
    );

    match message.role {
        Role::Assistant => {
            // 空的 assistant 内容不写 content 字段，避免某些网关把空串当错误。
            let text = join_text(message);
            if !text.is_empty() {
                object.insert("content".into(), Value::String(text));
            }
            let calls: Vec<Value> = message
                .content
                .iter()
                .filter_map(|part| match part {
                    Part::ToolCall {
                        id,
                        name,
                        arguments,
                    } => {
                        let mut function = Map::new();
                        function.insert("name".into(), Value::String(name.clone()));
                        function.insert("arguments".into(), Value::String(arguments.clone()));
                        let mut call = Map::new();
                        call.insert("id".into(), Value::String(id.clone()));
                        call.insert("type".into(), Value::String("function".into()));
                        call.insert("function".into(), Value::Object(function));
                        Some(Value::Object(call))
                    }
                    _ => None,
                })
                .collect();
            if !calls.is_empty() {
                object.insert("tool_calls".into(), Value::Array(calls));
            }
        }
        // 工具结果必须带 tool_call_id；旧消息可能只在 source 里存了 call_id。
        Role::Tool => {
            let call_id = message
                .tool_call_id
                .clone()
                .or_else(|| match &message.source {
                    MessageSource::Tool { call_id } => Some(call_id.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            object.insert("tool_call_id".into(), Value::String(call_id));
            object.insert("content".into(), Value::String(join_text(message)));
        }
        Role::System | Role::User | Role::Developer => {
            object.insert("content".into(), Value::String(join_text(message)));
        }
    }

    Value::Object(object)
}

/// 文本部分用换行拼接；图片与推理被丢弃。
fn join_text(message: &Message) -> String {
    let mut texts: Vec<&str> = Vec::new();
    for part in &message.content {
        if let Part::Text { text } = part {
            texts.push(text.as_str());
        }
    }
    texts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_core::MessageSource;
    use drust_llm::ToolSpec;

    fn request(messages: Vec<Message>) -> ModelRequest {
        ModelRequest {
            model: "gpt-4o-mini".to_string(),
            system: Some("be brief".to_string()),
            messages,
            tools: Vec::new(),
            temperature: None,
            max_tokens: None,
        }
    }

    fn assistant_with_tool_call() -> Message {
        Message::assistant(
            vec![
                Part::Reasoning {
                    text: "private chain of thought".to_string(),
                },
                Part::text("let me look"),
                Part::ToolCall {
                    id: "call_0123456789abcdef".to_string(),
                    name: "lookup".to_string(),
                    arguments: "{\"q\":\"rust\"}".to_string(),
                },
            ],
            1_700_000_000_000,
            MessageSource::model("openai-compatible", "gpt-4o-mini"),
        )
    }

    // assistant 的推理不回传，文本与 tool_calls 按 OpenAI 形状发出。
    #[test]
    fn assistant_tool_call_is_sent_without_reasoning() {
        let body = build_body(&request(vec![assistant_with_tool_call()]), true);
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "be brief");

        let assistant = &messages[1];
        assert_eq!(assistant["role"], "assistant");
        assert_eq!(assistant["content"], "let me look");
        assert!(assistant.get("reasoning").is_none());
        assert!(!assistant.to_string().contains("private chain of thought"));

        let calls = assistant["tool_calls"]
            .as_array()
            .expect("tool_calls array");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["id"], "call_0123456789abcdef");
        assert_eq!(calls[0]["type"], "function");
        assert_eq!(calls[0]["function"]["name"], "lookup");
        assert_eq!(calls[0]["function"]["arguments"], "{\"q\":\"rust\"}");

        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    // tool 结果消息携带 tool_call_id 与文本内容。
    #[test]
    fn tool_result_message_carries_tool_call_id() {
        let message = Message::tool_result("call_0123456789abcdef", "42", false, 1_700_000_000_001);
        let body = build_body(&request(vec![message]), true);
        let mapped = &body["messages"].as_array().expect("messages array")[1];
        assert_eq!(mapped["role"], "tool");
        assert_eq!(mapped["tool_call_id"], "call_0123456789abcdef");
        assert_eq!(mapped["content"], "42");
        assert!(mapped.get("tool_calls").is_none());
    }

    // 工具与采样参数都可选；缺省时对应字段不出现。
    #[test]
    fn tools_and_sampling_options_are_optional() {
        let mut request = request(Vec::new());
        request.tools = vec![ToolSpec {
            name: "lookup".to_string(),
            description: "Find things".to_string(),
            parameters: serde_json::json!({ "type": "object" }),
        }];
        request.temperature = Some(0.25);
        request.max_tokens = Some(512);

        let body = build_body(&request, true);
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "lookup");
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["temperature"], 0.25);
        assert_eq!(body["max_tokens"], 512);

        let mut bare = request;
        bare.tools.clear();
        bare.temperature = None;
        bare.max_tokens = None;
        let body = build_body(&bare, false);
        assert!(body.get("tools").is_none());
        assert!(body.get("tool_choice").is_none());
        assert!(body.get("temperature").is_none());
        assert!(body.get("max_tokens").is_none());
        assert_eq!(body["stream"], false);
        assert!(body.get("stream_options").is_none());
    }
}
