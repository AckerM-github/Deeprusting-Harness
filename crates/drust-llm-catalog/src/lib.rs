//! 内置 provider 候选注册表：把各家 provider 工厂登记成 runtime 的默认候选。
//!
//! 这里只做注册，不实现协议也不解析预设行。新增 provider 时写一个新 crate 实现
//! `ProviderFactory`，在 [`default_provider_registry`] 登记候选，再用预设行的
//! `kind` 选中它；runtime 与 headless 不需要增加按 kind 的分支。
//!
//! 关键不变量：注册顺序不影响结果（按 kind 排序）；未知 kind 的报错由
//! `drust-llm` 的注册表带上完整的已知列表。

use std::sync::Arc;

use drust_llm::ProviderRegistry;
use drust_llm_anthropic::AnthropicFactory;
use drust_llm_deepseek::DeepSeekFactory;
use drust_llm_openai::OpenAiFactory;

/// 内置 provider 候选表：anthropic、deepseek 与 openai。
///
/// 宿主可以用它做 `--provider` 预检，也可以用自己构造的 [`ProviderRegistry`]
/// 整表替换（见 `RuntimeConfig::with_provider_registry`）。新增内置 provider
/// 只需要在这里多注册一个工厂，不改 runtime 的装配逻辑。
pub fn default_provider_registry() -> ProviderRegistry {
    ProviderRegistry::new()
        .with(Arc::new(AnthropicFactory::new()))
        .with(Arc::new(DeepSeekFactory::new()))
        .with(Arc::new(OpenAiFactory::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 默认候选必须包含三家内置 provider，并按 kind 排序暴露元数据与 schema。
    #[test]
    fn the_default_catalog_registers_the_three_builtin_providers() {
        let registry = default_provider_registry();
        assert_eq!(registry.kinds(), vec!["anthropic", "deepseek", "openai"]);

        let metadata = registry.metadata();
        assert_eq!(
            metadata.iter().map(|entry| entry.kind).collect::<Vec<_>>(),
            vec!["anthropic", "deepseek", "openai"]
        );
        for entry in metadata {
            assert!(!entry.display_name.is_empty(), "{entry:?}");
            assert!(!entry.description.is_empty(), "{entry:?}");
            assert!(entry.default_base_url.is_some(), "{entry:?}");
            assert_eq!(entry.config_schema["type"], "object");
            assert_eq!(
                entry.config_schema["properties"]["kind"]["const"],
                entry.kind
            );
        }
    }
}
