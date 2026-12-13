//! The DeepSeek provider wrapper.

use async_trait::async_trait;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_llm_openai::{OpenAiConfig, OpenAiProvider};
use tokio::sync::mpsc;

/// DeepSeek's OpenAI-compatible endpoint root.
pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com/v1";

/// A provider that talks to DeepSeek, reported under its own name.
///
/// The wire work is delegated to [OpenAiProvider]; the wrapper exists so the
/// runtime records and logs the provider as deepseek rather than as the generic
/// openai-compatible transport.
#[derive(Debug, Clone)]
pub struct DeepSeekProvider {
    inner: OpenAiProvider,
}

impl DeepSeekProvider {
    /// Build a provider from explicit settings.
    pub fn new(config: OpenAiConfig) -> Result<Self, LlmError> {
        let inner = OpenAiProvider::new(config)?;
        Ok(Self { inner })
    }
}

#[async_trait]
impl LlmProvider for DeepSeekProvider {
    fn name(&self) -> &str {
        "deepseek"
    }

    async fn stream(
        &self,
        request: ModelRequest,
        tx: mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        self.inner.stream(request, tx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_provider_reports_the_deepseek_name() {
        let provider = DeepSeekProvider::new(OpenAiConfig {
            base_url: DEFAULT_BASE_URL.to_string(),
            api_key: "test-key".to_string(),
            model: "deepseek-chat".to_string(),
        })
        .expect("provider");
        assert_eq!(provider.name(), "deepseek");
    }

    #[test]
    fn a_missing_key_is_rejected() {
        let error = DeepSeekProvider::new(OpenAiConfig {
            base_url: DEFAULT_BASE_URL.to_string(),
            api_key: String::new(),
            model: "deepseek-chat".to_string(),
        })
        .expect_err("missing key");
        assert!(error.to_string().contains("missing API key"));
    }
}
