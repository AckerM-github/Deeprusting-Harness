//! The deepseek registry factory.

use std::sync::Arc;

use drust_llm::{LlmError, LlmProvider, ProviderFactory, ProviderSpec};
use drust_llm_openai::OpenAiConfig;

use crate::provider::{DeepSeekProvider, DEFAULT_BASE_URL};

/// Builds DeepSeek providers from a [ProviderSpec].
///
/// Credential precedence is the spec, then DEEPSEEK_API_KEY, then DRUST_API_KEY;
/// the endpoint is the spec override or [DEFAULT_BASE_URL].
#[derive(Debug, Default, Clone, Copy)]
pub struct DeepSeekFactory;

impl DeepSeekFactory {
    /// A factory value.
    pub fn new() -> Self {
        Self
    }
}

impl ProviderFactory for DeepSeekFactory {
    fn kind(&self) -> &'static str {
        "deepseek"
    }

    fn default_base_url(&self) -> Option<&'static str> {
        Some(DEFAULT_BASE_URL)
    }

    fn build(&self, spec: &ProviderSpec) -> Result<Arc<dyn LlmProvider>, LlmError> {
        let api_key = spec
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
            .or_else(|| env_value(&["DEEPSEEK_API_KEY", "DRUST_API_KEY"]))
            .unwrap_or_default();
        let base_url = spec
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let provider = DeepSeekProvider::new(OpenAiConfig {
            base_url,
            api_key,
            model: spec.model.clone(),
        })?;
        Ok(Arc::new(provider))
    }
}

/// First non-empty value among names, in order.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spec_builds_a_deepseek_provider() {
        let spec = ProviderSpec::new("deepseek", "deepseek-chat").with_api_key("test-key");
        let provider = DeepSeekFactory.build(&spec).expect("build");
        assert_eq!(provider.name(), "deepseek");
        assert_eq!(DeepSeekFactory.kind(), "deepseek");
        assert_eq!(DeepSeekFactory.default_base_url(), Some(DEFAULT_BASE_URL));
    }

    #[test]
    fn a_base_url_override_is_accepted() {
        let spec = ProviderSpec::new("deepseek", "deepseek-chat")
            .with_api_key("test-key")
            .with_base_url("http://127.0.0.1:1/v1");
        assert!(DeepSeekFactory.build(&spec).is_ok());
    }
}
