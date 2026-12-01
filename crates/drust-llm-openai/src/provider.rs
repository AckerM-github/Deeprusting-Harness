//! HTTP transport for an OpenAI-compatible chat-completions endpoint.

use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use futures::StreamExt;
use tokio::sync::mpsc;

use crate::config::OpenAiConfig;
use crate::sse::SseState;
use crate::wire::build_body;

/// Maximum number of characters of an error body echoed back to the caller.
const MAX_ERROR_BODY_CHARS: usize = 2000;

/// Streaming provider for any endpoint that speaks the OpenAI
/// chat-completions protocol with SSE streaming.
#[derive(Debug, Clone)]
pub struct OpenAiProvider {
    client: reqwest::Client,
    config: OpenAiConfig,
}

impl OpenAiProvider {
    /// Build a provider from explicit settings.
    ///
    /// Fails when the API key or base URL is empty, or when the HTTP client
    /// cannot be constructed.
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

    /// Build a provider from environment variables.
    ///
    /// `OPENAI_API_KEY`, `OPENAI_BASE_URL`, and `OPENAI_MODEL` win; the
    /// matching `DRUST_*` variables are fallbacks. The API key is required.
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

/// First non-empty value among `names`, in order.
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

/// Forward one event, translating a dropped receiver into [`LlmError::Cancelled`].
async fn send_event(tx: &mpsc::Sender<LlmEvent>, event: LlmEvent) -> Result<(), LlmError> {
    tx.send(event).await.map_err(|_| LlmError::Cancelled)
}

/// Keep an error body short enough to sit in an error message.
fn truncate_error_body(body: &str) -> String {
    body.chars().take(MAX_ERROR_BODY_CHARS).collect()
}
