//! The DeepSeek wire end to end against a local fake server.
//!
//! DeepSeek speaks the OpenAI chat-completions protocol, so the adapter promises
//! exactly three things: the request path, the bearer credential, and SSE deltas
//! that match the OpenAI shape.

use std::sync::Arc;

use drust_core::{Message, MessageSource};
use drust_llm::{LlmEvent, LlmProvider, ModelRequest, Usage};
use drust_llm_deepseek::DeepSeekProvider;
use drust_llm_openai::OpenAiConfig;
use drust_session::FinishReason;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Mutex};

/// One canned streaming reply: two text deltas, then a usage-bearing stop chunk.
const HELLO_BODY: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello \"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\n",
    "data: [DONE]\n\n"
);

/// A one-shot HTTP server that answers a single request with a canned body.
struct FakeServer {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl FakeServer {
    async fn start(body: &'static str) -> Self {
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
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });
        Self {
            base_url: format!("http://{address}/v1"),
            requests,
        }
    }

    async fn requests(&self) -> Vec<String> {
        self.requests.lock().await.clone()
    }
}

/// Read one complete HTTP request (headers plus the declared body).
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
            if buffer.len() >= head_end + content_length(&buffer[..head_end]) {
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
    text.lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .and_then(|value| value.trim().parse().ok())
        })
        .unwrap_or(0)
}

#[tokio::test]
async fn a_deepseek_turn_uses_chat_completions_with_a_bearer_token_and_sse_deltas() {
    let server = FakeServer::start(HELLO_BODY).await;
    let provider = DeepSeekProvider::new(OpenAiConfig {
        base_url: server.base_url.clone(),
        api_key: "test-key".to_string(),
        model: "deepseek-chat".to_string(),
    })
    .expect("provider");

    let (tx, mut rx) = mpsc::channel(32);
    let request = ModelRequest {
        model: "deepseek-chat".to_string(),
        system: Some("be brief".to_string()),
        messages: vec![Message::user("hi", 0, MessageSource::User)],
        tools: Vec::new(),
        temperature: None,
        max_tokens: Some(64),
    };
    let reply = provider.stream(request, tx).await.expect("reply");

    let mut deltas = String::new();
    let mut usages = Vec::new();
    while let Some(event) = rx.recv().await {
        match event {
            LlmEvent::TextDelta(text) => deltas.push_str(&text),
            LlmEvent::Usage(usage) => usages.push(usage),
            _ => {}
        }
    }
    assert_eq!(deltas, "hello world");
    assert_eq!(reply.text, "hello world");
    assert_eq!(reply.finish_reason, FinishReason::Stop);
    assert_eq!(
        reply.usage,
        Some(Usage {
            input_tokens: 5,
            output_tokens: 2,
        })
    );
    assert_eq!(
        usages,
        vec![Usage {
            input_tokens: 5,
            output_tokens: 2,
        }]
    );

    let requests = server.requests().await;
    assert_eq!(requests.len(), 1, "one request per turn");
    let wire = &requests[0];
    assert!(
        wire.starts_with("POST /v1/chat/completions"),
        "deepseek reuses the chat completions path: {wire}"
    );
    assert!(
        wire.to_ascii_lowercase()
            .contains("authorization: bearer test-key"),
        "the credential travels as a bearer token: {wire}"
    );
    assert!(wire.contains("\"stream\":true"), "{wire}");
    assert!(wire.contains("\"model\":\"deepseek-chat\""), "{wire}");
}
