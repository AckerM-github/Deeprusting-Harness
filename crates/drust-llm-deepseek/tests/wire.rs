//! DeepSeek 线上行为的端到端测试：对本地假服务器发起真实 HTTP 请求。
//!
//! DeepSeek 说 OpenAI chat-completions 协议，因此适配层只承诺三件事：请求路径、
//! Bearer 凭据，以及与 OpenAI 形状一致的 SSE 增量。

use std::sync::Arc;

use drust_core::{Message, MessageSource};
use drust_llm::{LlmEvent, LlmProvider, ModelRequest, Usage};
use drust_llm_deepseek::DeepSeekProvider;
use drust_llm_openai::OpenAiConfig;
use drust_session::FinishReason;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Mutex};

/// 一份固定的流式回复：两个文本增量，最后一个带 usage 的 stop 分块。
const HELLO_BODY: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello \"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\n",
    "data: [DONE]\n\n"
);

/// 一次性 HTTP 服务器：对单个请求返回固定响应体。
struct FakeServer {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl FakeServer {
    /// 绑定随机端口并开始监听；只接受并回答一个请求。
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

// 一轮对话只发一次请求：路径、Bearer 头、SSE 增量与 usage 全都符合 OpenAI 形状。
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
