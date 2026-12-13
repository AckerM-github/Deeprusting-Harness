/// Settings for the Anthropic Messages API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicConfig {
    /// API origin, without a trailing slash; /v1/messages is appended.
    pub base_url: String,
    /// Sent in the x-api-key header.
    pub api_key: String,
    /// Default model id used when a request does not name one.
    pub model: String,
}

impl AnthropicConfig {
    /// Anthropic's public API with the default model.
    pub fn anthropic(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.anthropic.com".to_string(),
            api_key: api_key.into(),
            model: "claude-sonnet-4-5".to_string(),
        }
    }
}

/// Version pin sent as anthropic-version on every request.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
