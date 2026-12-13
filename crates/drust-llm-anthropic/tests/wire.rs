//! Anthropic 适配层的端到端线上测试：对本地假服务器发起真实 HTTP 请求。
//!
//! 覆盖两件事：非 2xx 转成带状态码的错误，以及流式回复被装配并映射回原生类型。

use std::net::SocketAddr;
use std::sync::Arc;

use drust_core::{Message, MessageSource};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelRequest, Usage};
use drust_llm_anthropic::{AnthropicConfig, AnthropicProvider};
use drust_session::FinishReason;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Mutex};

/// 一次性 HTTP 服务器：对单个请求返回固定响应体。
struct FakeServer {
    address: SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
}

impl FakeServer {
    /// 绑定随机端口并开始监听；只接受并回答一个请求。
    async fn start(status_line: &'static str, content_type: &'static str, body: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let request = read_request(&mut socket).await;
            recorded.lock().await.push(request);
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });
        Self { address, requests }
    }

    /// 本地假服务器的 base URL。
    fn base_url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// 已收到请求的原始文本（测试断言路径与请求头）。
    async fn requests(&self) -> Vec<String> {
        self.requests.lock().await.clone()
    }
}

/// 读完一个完整 HTTP 请求（请求头加上声明的请求体）。
async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match socket.read(&mut chunk).await {
            Ok(0) => break,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(_) => break,
        }
        if let Some(head_end) = find_headers_end(&buffer) {
            let declared = content_length(&buffer[..head_end]);
            if buffer.len() >= head_end + declared {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

fn find_headers_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn content_length(headers: &[u8]) -> usize {
    let text = String::from_utf8_lossy(headers);
    for line in text.lines() {
        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            return rest.trim().parse().unwrap_or(0);
        }
    }
    0
}

fn provider(server: &FakeServer) -> AnthropicProvider {
    AnthropicProvider::new(AnthropicConfig {
        base_url: server.base_url(),
        api_key: "test-key".to_string(),
        model: "claude-test".to_string(),
    })
    .expect("provider")
}

fn request() -> ModelRequest {
    ModelRequest {
        model: "claude-test".to_string(),
        system: Some("be brief".to_string()),
        messages: vec![Message::user("hi", 0, MessageSource::User)],
        tools: Vec::new(),
        temperature: None,
        max_tokens: Some(128),
    }
}

async fn collect(mut rx: mpsc::Receiver<LlmEvent>) -> Vec<LlmEvent> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

// 400 响应转成带状态码与响应体的 LlmError::Status，请求仍按 Anthropic 协议发出。
#[tokio::test]
async fn a_400_response_becomes_a_status_error() {
    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#;
    let server = FakeServer::start("400 Bad Request", "application/json", body.to_string()).await;
    let (tx, _rx) = mpsc::channel(64);

    let error = match provider(&server).stream(request(), tx).await {
        Ok(_) => panic!("a 400 must not produce a reply"),
        Err(error) => error,
    };
    match &error {
        LlmError::Status { code, body } => {
            assert_eq!(*code, 400);
            assert!(body.contains("invalid_request_error"));
        }
        other => panic!("unexpected error: {other}"),
    }

    let requests = server.requests().await;
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert!(request.starts_with("POST /v1/messages HTTP/1.1"));
    assert!(request.to_ascii_lowercase().contains("x-api-key: test-key"));
    assert!(request
        .to_ascii_lowercase()
        .contains("anthropic-version: 2023-06-01"));
    assert!(request.contains("\"stream\":true"));
    assert!(request.contains("\"model\":\"claude-test\""));
}

// 流式回复被装配成 ModelReply：文本、tool_use、usage、stop_reason 都对。
#[tokio::test]
async fn a_streaming_reply_is_assembled_and_mapped() {
    let body = concat!(
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","content":[],"stop_reason":null,"usage":{"input_tokens":25,"output_tokens":1}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"get_weather","input":{}}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"city\":\"Paris\"}"}}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":12}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n"
    );
    let server = FakeServer::start("200 OK", "text/event-stream", body.to_string()).await;
    let (tx, rx) = mpsc::channel(256);

    let reply = provider(&server)
        .stream(request(), tx)
        .await
        .expect("reply");

    assert_eq!(reply.text, "Hello");
    assert_eq!(reply.finish_reason, FinishReason::ToolCalls);
    assert_eq!(reply.tool_calls.len(), 1);
    assert_eq!(reply.tool_calls[0].id, "toolu_1");
    assert_eq!(reply.tool_calls[0].name, "get_weather");
    assert_eq!(reply.tool_calls[0].arguments, r#"{"city":"Paris"}"#);
    assert_eq!(
        reply.usage,
        Some(Usage {
            input_tokens: 25,
            output_tokens: 12
        })
    );

    let events = collect(rx).await;
    assert!(events
        .iter()
        .any(|event| matches!(event, LlmEvent::TextDelta(text) if text == "Hello")));
    assert!(events.iter().any(
        |event| matches!(event, LlmEvent::ToolCallStarted { id, name, .. } if id == "toolu_1" && name == "get_weather")
    ));
    assert!(events.iter().any(
        |event| matches!(event, LlmEvent::ToolCallArgsDelta { delta, .. } if delta == r#"{"city":"Paris"}"#)
    ));
    assert!(events
        .iter()
        .any(|event| matches!(event, LlmEvent::Done(FinishReason::ToolCalls))));
}
