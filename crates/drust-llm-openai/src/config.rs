//! OpenAI 兼容 chat-completions 端点的配置类型。
//!
//! 只存值，不做校验；`/chat/completions` 的拼接与去重斜杠在 `provider` 里。

/// OpenAI 兼容 chat-completions 端点的配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAiConfig {
    /// 端点根，末尾不带斜杠；使用时会拼上 `/chat/completions`。
    pub base_url: String,
    /// 放在 `Authorization` 头里的 Bearer token。
    pub api_key: String,
    /// 请求未指定模型时使用的默认模型 id。
    pub model: String,
}

impl OpenAiConfig {
    /// DeepSeek 的 OpenAI 兼容端点。
    pub fn deepseek(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: api_key.into(),
            model: "deepseek-chat".to_string(),
        }
    }

    /// OpenAI 官方端点。
    pub fn openai(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: api_key.into(),
            model: "gpt-4o-mini".to_string(),
        }
    }
}
