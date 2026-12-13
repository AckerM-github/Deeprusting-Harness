//! DeepSeek provider 包装层。
//!
//! 不实现协议：只把名字改成 deepseek，其余全部委托给 `drust-llm-openai`。

use async_trait::async_trait;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_llm_openai::{OpenAiConfig, OpenAiProvider};
use tokio::sync::mpsc;

/// DeepSeek 的 OpenAI 兼容端点根。
pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com/v1";

/// 与 DeepSeek 通信、但以自己名字上报的 provider。
///
/// 线上工作全部委托给 `OpenAiProvider`；这层包装存在的意义是让运行时把 provider
/// 记录/打印成 deepseek，而不是通用的 openai-compatible 传输。
#[derive(Debug, Clone)]
pub struct DeepSeekProvider {
    inner: OpenAiProvider,
}

impl DeepSeekProvider {
    /// 用显式配置构造 provider。
    ///
    /// # Errors
    ///
    /// API key 或 base URL 为空时返回 [`LlmError`]。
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

    // 包装层报告自己的名字 deepseek。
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

    // 缺少 API key 时构造失败。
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
