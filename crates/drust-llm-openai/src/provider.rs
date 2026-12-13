//! OpenAI 兼容 chat-completions 端点的 HTTP 传输。
//!
//! 这里只做 HTTP 与流式转接；请求体形状在 `wire`、SSE 解析在 `sse`，均可离线测试。

use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use futures::StreamExt;
use tokio::sync::mpsc;

use crate::config::OpenAiConfig;
use crate::sse::SseState;
use crate::wire::build_body;

/// 错误响应体回显给调用方的最大字符数。
const MAX_ERROR_BODY_CHARS: usize = 2000;

/// 任何说 OpenAI chat-completions 协议、支持 SSE 流式的端点都能用的 provider。
#[derive(Debug, Clone)]
pub struct OpenAiProvider {
    client: reqwest::Client,
    config: OpenAiConfig,
}

impl OpenAiProvider {
    /// 用显式配置构造 provider。
    ///
    /// # Errors
    ///
    /// API key 或 base URL 为空、或 HTTP client 构造失败时返回 [`LlmError`]。
    /// 会去掉 base URL 末尾的斜杠，避免拼出双斜杠路径。
    pub fn new(config: OpenAiConfig) -> Result<Self, LlmError> {
        let api_key = config.api_key.trim().to_string();
        if api_key.is_empty() {
            return Err(LlmError::Protocol("missing API key".to_string()));
        }
        let base_url = config.base_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return Err(LlmError::Protocol("missing base URL".to_string()));
        }
        let client = reqwest::Client::builder()
            .build()
            .map_err(|err| LlmError::Transport(format!("failed to build HTTP client: {err}")))?;
        Ok(Self {
            client,
            config: OpenAiConfig {
                base_url,
                api_key,
                model: config.model,
            },
        })
    }

    /// 从环境变量构造 provider。
    ///
    /// `OPENAI_API_KEY`、`OPENAI_BASE_URL`、`OPENAI_MODEL` 优先，对应的 `DRUST_*`
    /// 变量是后备。API key 必需。
    ///
    /// # Errors
    ///
    /// 找不到 API key 或构造 provider 失败时返回 [`LlmError`]。
    pub fn from_env() -> Result<Self, LlmError> {
        let api_key = env_value(&["OPENAI_API_KEY", "DRUST_API_KEY"])
            .ok_or_else(|| LlmError::Protocol("missing API key".to_string()))?;
        let base_url = env_value(&["OPENAI_BASE_URL", "DRUST_BASE_URL"])
            .unwrap_or_else(|| "https://api.openai.com/v1".to_string());
        let model = env_value(&["OPENAI_MODEL", "DRUST_MODEL"])
            .unwrap_or_else(|| "gpt-4o-mini".to_string());
        Self::new(OpenAiConfig {
            base_url,
            api_key,
            model,
        })
    }
}

// 按顺序取第一个非空的环境变量值。
fn env_value(names: &[&str]) -> Option<String> {
    for name in names {
        if let Ok(value) = std::env::var(name) {
            let value = value.trim().to_string();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

#[async_trait::async_trait]
impl LlmProvider for OpenAiProvider {
    fn name(&self) -> &str {
        "openai-compatible"
    }

    async fn stream(
        &self,
        mut request: ModelRequest,
        tx: mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        if request.model.trim().is_empty() {
            request.model = self.config.model.clone();
        }

        let url = format!("{}/chat/completions", self.config.base_url);
        let body = build_body(&request, true);
        let payload = serde_json::to_vec(&body)
            .map_err(|err| LlmError::Decode(format!("failed to encode request body: {err}")))?;
        let response = self
            .client
            .post(&url)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {}", self.config.api_key),
            )
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await
            .map_err(|err| LlmError::Transport(format!("request failed: {err}")))?;

        let status = response.status();
        // 非 2xx 一律转成带状态码与截短响应体的 LlmError::Status。
        if !status.is_success() {
            let code = status.as_u16();
            let body = response
                .text()
                .await
                .map_err(|err| LlmError::Transport(format!("failed to read error body: {err}")))?;
            return Err(LlmError::Status {
                code,
                body: truncate_error_body(&body),
            });
        }

        let mut stream = response.bytes_stream();
        let mut state = SseState::new();
        // 逐块喂给纯解析器；Done 事件只转发一次，流提前结束时补发。
        let mut done_sent = false;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|err| LlmError::Transport(format!("response stream error: {err}")))?;
            for event in state.feed(&chunk) {
                if matches!(event, LlmEvent::Done(_)) {
                    done_sent = true;
                }
                send_event(&tx, event).await?;
            }
            if let Some(err) = state.take_error() {
                return Err(err);
            }
        }

        if !done_sent {
            let finish_reason = state.finish_reason();
            send_event(&tx, LlmEvent::Done(finish_reason)).await?;
        }

        let text = state.text().to_string();
        let reasoning = state.reasoning().to_string();
        let (tool_calls, finish_reason, usage) = state.finish();
        Ok(ModelReply {
            text,
            reasoning,
            tool_calls,
            finish_reason,
            usage,
        })
    }
}

/// 转发一个事件；接收端被丢弃时转换为 [`LlmError::Cancelled`]。
async fn send_event(tx: &mpsc::Sender<LlmEvent>, event: LlmEvent) -> Result<(), LlmError> {
    tx.send(event).await.map_err(|_| LlmError::Cancelled)
}

/// 截短错误响应体，使其适合放进错误消息。
fn truncate_error_body(body: &str) -> String {
    body.chars().take(MAX_ERROR_BODY_CHARS).collect()
}
