//! Anthropic Messages API 的 HTTP 传输。
//!
//! 只做 HTTP 与流式转接：请求体形状在 `wire`、SSE 解析在 `sse`，均可离线测试。

use async_trait::async_trait;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use futures::StreamExt;
use tokio::sync::mpsc;

use crate::config::{AnthropicConfig, ANTHROPIC_VERSION};
use crate::sse::SseState;
use crate::wire::build_body;

/// 错误响应体回显给调用方的最大字符数。
const MAX_ERROR_BODY_CHARS: usize = 2000;

/// Anthropic Messages API 的流式 provider。
#[derive(Debug, Clone)]
pub struct AnthropicProvider {
    client: reqwest::Client,
    config: AnthropicConfig,
}

impl AnthropicProvider {
    /// 用显式配置构造 provider。
    ///
    /// # Errors
    ///
    /// API key 或 base URL 为空、或 HTTP client 构造失败时返回 [`LlmError`]。
    pub fn new(config: AnthropicConfig) -> Result<Self, LlmError> {
        let api_key = config.api_key.trim().to_string();
        if api_key.is_empty() {
            return Err(LlmError::Protocol("missing API key".to_string()));
        }
        let base_url = normalize_base_url(&config.base_url)?;
        let client = reqwest::Client::builder()
            .build()
            .map_err(|err| LlmError::Transport(format!("failed to build HTTP client: {err}")))?;
        Ok(Self {
            client,
            config: AnthropicConfig {
                base_url,
                api_key,
                model: config.model,
            },
        })
    }

    /// 完整的 Messages API URL。
    fn messages_url(&self) -> String {
        format!("{}/v1/messages", self.config.base_url)
    }
}

/// 去掉末尾斜杠并容忍调用方已经带上 `/v1`：内部统一按不带 `/v1` 的源拼接。
///
/// # Errors
///
/// 处理完为空的地址返回协议错误。
fn normalize_base_url(base_url: &str) -> Result<String, LlmError> {
    let base_url = base_url.trim().trim_end_matches('/');
    let base_url = base_url.strip_suffix("/v1").unwrap_or(base_url);
    let base_url = base_url.trim_end_matches('/');
    if base_url.is_empty() {
        return Err(LlmError::Protocol("missing base URL".to_string()));
    }
    Ok(base_url.to_string())
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    fn name(&self) -> &str {
        "anthropic"
    }

    async fn stream(
        &self,
        mut request: ModelRequest,
        tx: mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        if request.model.trim().is_empty() {
            request.model = self.config.model.clone();
        }

        let url = self.messages_url();
        let body = build_body(&request);
        let payload = serde_json::to_vec(&body)
            .map_err(|err| LlmError::Decode(format!("failed to encode request body: {err}")))?;
        let response = self
            .client
            .post(&url)
            .header("x-api-key", &self.config.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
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

        Ok(state.into_reply())
    }
}

/// 转发一个事件；接收端被丢弃时转换为 `LlmError::Cancelled`。
async fn send_event(tx: &mpsc::Sender<LlmEvent>, event: LlmEvent) -> Result<(), LlmError> {
    tx.send(event).await.map_err(|_| LlmError::Cancelled)
}

/// 截短错误响应体，使其适合放进错误消息。
fn truncate_error_body(body: &str) -> String {
    body.chars().take(MAX_ERROR_BODY_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // 末尾斜杠与可选的 /v1 都被规范化，空白地址报错。
    #[test]
    fn the_base_url_is_normalized_and_v1_is_optional() {
        assert_eq!(
            normalize_base_url("https://api.anthropic.com/").expect("base"),
            "https://api.anthropic.com"
        );
        assert_eq!(
            normalize_base_url("https://api.anthropic.com/v1").expect("base"),
            "https://api.anthropic.com"
        );
        assert!(normalize_base_url("  ").is_err());
    }

    // 缺少 API key 时构造失败。
    #[test]
    fn a_missing_key_is_rejected() {
        let error = AnthropicProvider::new(AnthropicConfig {
            base_url: "https://api.anthropic.com".to_string(),
            api_key: String::new(),
            model: "claude-test".to_string(),
        })
        .expect_err("missing key");
        assert!(error.to_string().contains("missing API key"));
    }
}
