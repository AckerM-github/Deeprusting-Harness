//! The anthropic registry factory.

use std::sync::Arc;

use drust_llm::{LlmError, LlmProvider, ProviderFactory, ProviderSpec};

use crate::config::AnthropicConfig;
use crate::provider::AnthropicProvider;

/// Anthropic's public API origin.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// Builds Anthropic providers from a ProviderSpec.
///
/// Credential precedence is the spec, then ANTHROPIC_API_KEY, then
/// DRUST_API_KEY; the endpoint is the spec override or DEFAULT_BASE_URL.
#[derive(Debug, Default, Clone, Copy)]
pub struct AnthropicFactory;

impl AnthropicFactory {
    /// A factory value.
    pub fn new() -> Self {
        Self
    }
}

impl ProviderFactory for AnthropicFactory {
    fn kind(&self) -> &'static str {
        "anthropic"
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
            .or_else(|| env_value(&["ANTHROPIC_API_KEY", "DRUST_API_KEY"]))
            .unwrap_or_default();
        let base_url = spec
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let provider = AnthropicProvider::new(AnthropicConfig {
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
    fn the_spec_builds_an_anthropic_provider() {
        let spec = ProviderSpec::new("anthropic", "claude-test").with_api_key("test-key");
        let provider = AnthropicFactory.build(&spec).expect("build");
        assert_eq!(provider.name(), "anthropic");
        assert_eq!(AnthropicFactory.kind(), "anthropic");
        assert_eq!(AnthropicFactory.default_base_url(), Some(DEFAULT_BASE_URL));
    }

    #[test]
    fn a_base_url_override_is_accepted() {
        let spec = ProviderSpec::new("anthropic", "claude-test")
            .with_api_key("test-key")
            .with_base_url("http://127.0.0.1:1");
        assert!(AnthropicFactory.build(&spec).is_ok());
    }
}
