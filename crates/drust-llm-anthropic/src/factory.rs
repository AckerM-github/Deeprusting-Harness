//! anthropic 的 provider 注册工厂：把 `ProviderSpec` 变成 `AnthropicProvider`。
//!
//! 凭据与端点的读取优先级在这里统一实现，provider 本身不读环境变量。

use std::sync::Arc;

use drust_llm::{LlmError, LlmProvider, ProviderFactory, ProviderSpec};

use crate::config::AnthropicConfig;
use crate::provider::AnthropicProvider;

/// Anthropic 公开 API 的源。
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// 从 `ProviderSpec` 构造 Anthropic provider。
///
/// 凭据优先级：spec → `ANTHROPIC_API_KEY` → `DRUST_API_KEY`；端点取 spec 覆盖值，
/// 否则用 `DEFAULT_BASE_URL`。
#[derive(Debug, Default, Clone, Copy)]
pub struct AnthropicFactory;

impl AnthropicFactory {
    /// 构造一个工厂值。
    pub fn new() -> Self {
        Self
    }
}

impl ProviderFactory for AnthropicFactory {
    /// 注册表里的 provider 类型名。
    fn kind(&self) -> &'static str {
        "anthropic"
    }

    /// 未显式配置端点时的默认端点。
    fn default_base_url(&self) -> Option<&'static str> {
        Some(DEFAULT_BASE_URL)
    }

    // 空字符串视为“未提供”，与未设置环境变量同样处理。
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

#[cfg(test)]
mod tests {
    use super::*;

    // spec 能构造出 anthropic provider，kind 与默认端点正确。
    #[test]
    fn the_spec_builds_an_anthropic_provider() {
        let spec = ProviderSpec::new("anthropic", "claude-test").with_api_key("test-key");
        let provider = AnthropicFactory.build(&spec).expect("build");
        assert_eq!(provider.name(), "anthropic");
        assert_eq!(AnthropicFactory.kind(), "anthropic");
        assert_eq!(AnthropicFactory.default_base_url(), Some(DEFAULT_BASE_URL));
    }

    // spec 的 base_url 覆盖被接受。
    #[test]
    fn a_base_url_override_is_accepted() {
        let spec = ProviderSpec::new("anthropic", "claude-test")
            .with_api_key("test-key")
            .with_base_url("http://127.0.0.1:1");
        assert!(AnthropicFactory.build(&spec).is_ok());
    }
}
