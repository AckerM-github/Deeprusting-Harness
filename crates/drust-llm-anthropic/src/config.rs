//! Anthropic Messages API 的配置类型。
//!
//! 只存值，不做校验；`/v1/messages` 的拼接与 URL 规范化在 `provider` 里。

/// Anthropic Messages API 的配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicConfig {
    /// API 源，末尾不带斜杠；使用时会拼上 `/v1/messages`。
    pub base_url: String,
    /// 放在 `x-api-key` 头里发送。
    pub api_key: String,
    /// 请求未指定模型时使用的默认模型 id。
    pub model: String,
}

impl AnthropicConfig {
    /// Anthropic 公开 API 与默认模型。
    pub fn anthropic(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.anthropic.com".to_string(),
            api_key: api_key.into(),
            model: "claude-sonnet-4-5".to_string(),
        }
    }
}

/// 每次请求都随 `anthropic-version` 头发送的版本钉。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
