//! OpenAI 官方端点的 provider 注册工厂：把 `ProviderSpec` 变成 `OpenAiProvider`。
//!
//! 与 deepseek 工厂同构：凭据与端点的读取优先级在这里统一实现，provider 本身
//! 不读环境变量；线上协议复用同一个 OpenAI 兼容传输层，差异只有默认端点。

use std::sync::Arc;

use drust_llm::{LlmError, LlmProvider, ProviderFactory, ProviderSpec};

use crate::config::OpenAiConfig;
use crate::provider::OpenAiProvider;

/// OpenAI 公开 API 的默认端点。
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// 从 `ProviderSpec` 构造 OpenAI provider。
///
/// 凭据优先级：spec → `OPENAI_API_KEY` → `DRUST_API_KEY`；端点取 spec 覆盖值，
/// 否则用 [`DEFAULT_BASE_URL`]。
#[derive(Debug, Default, Clone, Copy)]
pub struct OpenAiFactory;

impl OpenAiFactory {
    /// 构造一个工厂值。
    pub fn new() -> Self {
        Self
    }
}

impl ProviderFactory for OpenAiFactory {
    /// 注册表里的 provider 类型名。
    fn kind(&self) -> &'static str {
        "openai"
    }

    /// 面向用户与插件页的展示名。
    fn display_name(&self) -> &'static str {
        "OpenAI"
    }

    /// 协议与凭据回退约定。
    fn description(&self) -> &'static str {
        "OpenAI 官方 API（chat-completions 兼容）；凭据回退 OPENAI_API_KEY 或 DRUST_API_KEY。"
    }

    /// 未显式配置端点时的默认端点。
    fn default_base_url(&self) -> Option<&'static str> {
        Some(DEFAULT_BASE_URL)
    }

    // 空字符串视为“未提供”，与未设置环境变量同样处理；缺 key 时给出明确提示，
    // 而不是把空 Bearer token 发到线上。
    fn build(&self, spec: &ProviderSpec) -> Result<Arc<dyn LlmProvider>, LlmError> {
        let api_key = resolve_api_key(spec).ok_or_else(|| LlmError::Protocol(missing_key()))?;
        let base_url = spec
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let provider = OpenAiProvider::new(OpenAiConfig {
            base_url,
            api_key,
            model: spec.model.clone(),
        })?;
        Ok(Arc::new(provider))
    }
}

/// 解析实际使用的 API key：spec 优先，其次 `OPENAI_API_KEY`，最后 `DRUST_API_KEY`。
///
/// 装配层（headless 的 `check()` 等）也应通过它判断凭据是否可用，避免出现
/// “工厂能构建但预检提前拒绝”的不一致。
pub fn resolve_api_key(spec: &ProviderSpec) -> Option<String> {
    api_key_from(spec, env_value)
}

// 注入环境读取函数，便于确定性测试回退顺序（不改真实进程环境）。
fn api_key_from(spec: &ProviderSpec, lookup: impl Fn(&[&str]) -> Option<String>) -> Option<String> {
    spec.api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
        .or_else(|| lookup(&["OPENAI_API_KEY", "DRUST_API_KEY"]))
}

// 缺凭据时的统一提示，列全可用来源。
fn missing_key() -> String {
    "missing API key: set api_key in the provider spec, OPENAI_API_KEY or DRUST_API_KEY".to_string()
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

    // spec 能构造出 OpenAI provider：kind、默认端点与 wire 层 provider 名正确。
    #[test]
    fn the_spec_builds_an_openai_provider() {
        let spec = ProviderSpec::new("openai", "gpt-4o-mini").with_api_key("test-key");
        let provider = OpenAiFactory.build(&spec).expect("build");
        assert_eq!(provider.name(), "openai-compatible");
        assert_eq!(OpenAiFactory.kind(), "openai");
        assert_eq!(OpenAiFactory.default_base_url(), Some(DEFAULT_BASE_URL));
    }

    // 工厂元数据与配置 schema 必须描述自己的 kind、默认端点与展示信息。
    #[test]
    fn the_factory_describes_itself_for_the_provider_catalog() {
        let metadata = OpenAiFactory.metadata();
        assert_eq!(metadata.kind, "openai");
        assert_eq!(metadata.display_name, "OpenAI");
        assert_eq!(metadata.default_base_url, Some(DEFAULT_BASE_URL));
        assert!(metadata.description.contains("OPENAI_API_KEY"));
        assert_eq!(
            metadata.config_schema["properties"]["kind"]["const"],
            "openai"
        );
        assert_eq!(
            metadata.config_schema["properties"]["base_url"]["default"],
            DEFAULT_BASE_URL
        );
        assert_eq!(metadata.config_schema["additionalProperties"], false);
    }

    // spec 的 base_url 覆盖被接受（指向本地 mock 时不需要真的联网）。
    #[test]
    fn a_base_url_override_is_accepted() {
        let spec = ProviderSpec::new("openai", "gpt-4o-mini")
            .with_api_key("test-key")
            .with_base_url("http://127.0.0.1:1/v1");
        assert!(OpenAiFactory.build(&spec).is_ok());
    }

    // 凭据回退顺序：spec 非空值优先；否则依次问环境变量。
    #[test]
    fn the_api_key_falls_back_from_the_spec_to_the_vendor_env() {
        let spec = ProviderSpec::new("openai", "gpt-4o-mini").with_api_key("  spec-key  ");
        assert_eq!(
            api_key_from(&spec, |_| Some("env-key".to_string())).as_deref(),
            Some("spec-key")
        );

        let mut spec = ProviderSpec::new("openai", "gpt-4o-mini");
        spec.api_key = Some("   ".to_string());
        // RefCell 让 Fn 闭包记录收到的环境变量名（不借助 FnMut/可变捕获）。
        let asked = std::cell::RefCell::new(Vec::new());
        let key = api_key_from(&spec, |names| {
            *asked.borrow_mut() = names.iter().map(|name| name.to_string()).collect();
            Some("env-key".to_string())
        });
        assert_eq!(key.as_deref(), Some("env-key"));
        assert_eq!(*asked.borrow(), ["OPENAI_API_KEY", "DRUST_API_KEY"]);
    }

    // 没有任何来源时解析为 None，由 build 给出统一的缺凭据错误。
    #[test]
    fn a_missing_api_key_is_reported_not_sent_as_an_empty_bearer() {
        let spec = ProviderSpec::new("openai", "gpt-4o-mini");
        assert!(api_key_from(&spec, |_| None).is_none());
    }
}
