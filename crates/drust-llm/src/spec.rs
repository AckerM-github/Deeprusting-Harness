//! provider 选择：声明式 spec 与 kind→factory 注册表。
//!
//! spec 是配置边界：它说明要找哪个 provider 并携带凭据，但不了解任何厂商的
//! 线上格式。注册在某个 kind 下的 [ProviderFactory] 把 spec 变成具体的
//! [crate::LlmProvider]，[ProviderRegistry] 把 kind 映射到 factory，调用方因此
//! 只靠配置就能切换 provider。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::LlmError;
use crate::provider::LlmProvider;

/// 要构建哪个 provider、如何连到它。
///
/// 用 [ProviderSpec::new] 与各 `with_*` 辅助方法构造；它同时是配置文件里的
/// 序列化形式。api key 刻意从 [fmt::Debug] 中隐藏，使 spec 可以安全地打日志。
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSpec {
    /// 注册表 kind，例如 deepseek、anthropic 或 openai。
    pub kind: String,
    /// 发给 provider 的模型 ID。
    pub model: String,
    /// 端点覆盖值；每种 kind 都有自己的默认端点。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// 凭据；各 factory 会回退到自己的环境变量。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// 厂商私有扩展项，由 factory 自行读取；不使用它们的 factory 会忽略未知键。
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub options: serde_json::Map<String, serde_json::Value>,
}

impl ProviderSpec {
    /// 构造只含 kind 与 model、尚无端点与凭据的 spec。
    pub fn new(kind: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            model: model.into(),
            base_url: None,
            api_key: None,
            options: serde_json::Map::new(),
        }
    }

    /// 覆盖端点。
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// 设置凭据。
    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    /// 添加一个厂商私有选项。
    pub fn with_option(mut self, name: impl Into<String>, value: serde_json::Value) -> Self {
        self.options.insert(name.into(), value);
        self
    }

    /// spec 的 kind 是否等于给定值（比较前 trim）。
    pub fn is_kind(&self, kind: &str) -> bool {
        self.kind.trim() == kind
    }
}

impl fmt::Debug for ProviderSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 手动实现 Debug 的唯一目的：api_key 只打印 `<hidden>`，其余字段
        // 保持可诊断；options 只打印键名，避免把厂商私有数据写进日志。
        f.debug_struct("ProviderSpec")
            .field("kind", &self.kind)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<hidden>"))
            .field("options", &self.options.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// 一个已注册 provider 的描述，供插件页、诊断与配置校验使用。
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderMetadata {
    /// 注册表 kind。
    pub kind: &'static str,
    /// 面向用户与插件页的展示名。
    pub display_name: &'static str,
    /// 一句话说明该 provider 的协议或端点约定。
    pub description: &'static str,
    /// 未显式配置端点时使用的默认端点。
    pub default_base_url: Option<&'static str>,
    /// runtime-provider 行在该 kind 下的配置 schema。
    pub config_schema: serde_json::Value,
}

/// 生成 runtime-provider 行在某个 kind 下的配置 schema。
///
/// 字段与 provider 行配置一致：`kind`（固定为该 kind）、`model`、`base_url`、
/// `api_key`；全部可选，未知字段一律拒绝。schema 只描述字段形状与默认端点，
/// 不包含任何真实凭据。
pub fn provider_row_schema(
    kind: &str,
    default_base_url: Option<&str>,
    description: &str,
) -> serde_json::Value {
    let mut base_url = json!({ "type": "string" });
    if let Some(url) = default_base_url {
        base_url["default"] = json!(url);
    }
    let mut schema = json!({
        "type": "object",
        "properties": {
            "kind": { "type": "string", "const": kind },
            "model": { "type": "string" },
            "base_url": base_url,
            "api_key": {
                "type": "string",
                "description": "API key；缺省时由该 provider 的工厂按自身约定回退到环境变量。"
            }
        },
        "additionalProperties": false
    });
    if !description.is_empty() {
        schema["description"] = json!(description);
    }
    schema
}

/// 从 [ProviderSpec] 构建某一种 provider。
pub trait ProviderFactory: Send + Sync {
    /// 注册表键，也是 model.selected 里记录的 provider kind。
    fn kind(&self) -> &'static str;

    /// 面向用户与插件页的展示名；默认与 kind 相同。
    fn display_name(&self) -> &'static str {
        self.kind()
    }

    /// 一句话说明该 provider 的协议或端点约定；用于元数据与 schema。
    fn description(&self) -> &'static str {
        ""
    }

    /// spec 未覆盖端点时使用的默认端点。
    fn default_base_url(&self) -> Option<&'static str> {
        None
    }

    /// runtime-provider 行在该 kind 下接受的配置 schema。
    ///
    /// 默认按 kind、默认端点与描述生成，与 [ProviderSpec] 的字段一致；有额外
    /// 厂商私有配置的工厂可以覆盖它。
    fn config_schema(&self) -> serde_json::Value {
        provider_row_schema(self.kind(), self.default_base_url(), self.description())
    }

    /// 该 provider 的完整元数据：kind、展示名、描述、默认端点与配置 schema。
    fn metadata(&self) -> ProviderMetadata {
        ProviderMetadata {
            kind: self.kind(),
            display_name: self.display_name(),
            description: self.description(),
            default_base_url: self.default_base_url(),
            config_schema: self.config_schema(),
        }
    }

    /// 构建 provider。
    ///
    /// # Errors
    ///
    /// 凭据缺失、端点非法或厂商配置不完整时返回 [LlmError]。
    fn build(&self, spec: &ProviderSpec) -> Result<Arc<dyn LlmProvider>, LlmError>;
}

/// kind→factory 映射表。
///
/// 注册顺序无关紧要：[Self::kinds] 返回排序后的结果，[LlmError::UnknownProvider]
/// 里的已知 kind 列表因此也是稳定的。
#[derive(Clone, Default)]
pub struct ProviderRegistry {
    factories: BTreeMap<&'static str, Arc<dyn ProviderFactory>>,
}

impl ProviderRegistry {
    /// 空的注册表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册 factory；同 kind 的旧 factory 会被替换。
    pub fn register(&mut self, factory: Arc<dyn ProviderFactory>) -> &mut Self {
        self.factories.insert(factory.kind(), factory);
        self
    }

    /// [Self::register] 的构建器写法。
    pub fn with(mut self, factory: Arc<dyn ProviderFactory>) -> Self {
        self.register(factory);
        self
    }

    /// 返回为 kind 注册的 factory（若有）。
    pub fn get(&self, kind: &str) -> Option<Arc<dyn ProviderFactory>> {
        self.factories.get(kind.trim()).cloned()
    }

    /// kind 是否已注册。
    pub fn contains(&self, kind: &str) -> bool {
        self.factories.contains_key(kind.trim())
    }

    /// 所有已注册的 kind，已排序。
    pub fn kinds(&self) -> Vec<&'static str> {
        self.factories.keys().copied().collect()
    }

    /// 所有已注册 provider 的元数据，按 kind 升序。
    pub fn metadata(&self) -> Vec<ProviderMetadata> {
        self.factories
            .values()
            .map(|factory| factory.metadata())
            .collect()
    }

    /// 查某个 kind 的元数据；未注册时为 None。
    pub fn describe(&self, kind: &str) -> Option<ProviderMetadata> {
        self.factories
            .get(kind.trim())
            .map(|factory| factory.metadata())
    }

    /// 构建 spec 指定的 provider。
    ///
    /// # Errors
    ///
    /// spec.kind 未注册时返回 [LlmError::UnknownProvider]（附带已知 kind 列表）；
    /// 否则透传 factory 的构建错误。
    pub fn build(&self, spec: &ProviderSpec) -> Result<Arc<dyn LlmProvider>, LlmError> {
        let factory = self.factory(spec)?;
        factory.build(spec)
    }

    /// 只检查 spec.kind 是否已知，不构建任何东西。
    ///
    /// # Errors
    ///
    /// kind 未注册时返回 [LlmError::UnknownProvider]。
    pub fn validate(&self, spec: &ProviderSpec) -> Result<(), LlmError> {
        self.factory(spec).map(|_| ())
    }

    fn factory(&self, spec: &ProviderSpec) -> Result<Arc<dyn ProviderFactory>, LlmError> {
        // kind 比较前统一 trim：配置文件里常见的尾随空白不该被当成另一个 provider。
        let kind = spec.kind.trim();
        self.factories
            .get(kind)
            .cloned()
            .ok_or_else(|| LlmError::UnknownProvider {
                kind: spec.kind.clone(),
                known: self.kinds().into_iter().map(str::to_string).collect(),
            })
    }
}

impl fmt::Debug for ProviderRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 只打印 kind 列表：factory 内部可能持有凭据或 HTTP 客户端，不便展开。
        f.debug_struct("ProviderRegistry")
            .field("kinds", &self.kinds())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use tokio::sync::mpsc;

    use super::*;
    use crate::types::{LlmEvent, ModelReply, ModelRequest};

    struct FakeProvider(&'static str);

    #[async_trait]
    impl LlmProvider for FakeProvider {
        fn name(&self) -> &str {
            self.0
        }

        async fn stream(
            &self,
            _request: ModelRequest,
            _tx: mpsc::Sender<LlmEvent>,
        ) -> Result<ModelReply, LlmError> {
            Err(LlmError::Protocol("fake provider".to_string()))
        }
    }

    struct FakeFactory(&'static str);

    impl ProviderFactory for FakeFactory {
        fn kind(&self) -> &'static str {
            self.0
        }

        fn display_name(&self) -> &'static str {
            "Fake Provider"
        }

        fn description(&self) -> &'static str {
            "test-only provider"
        }

        fn default_base_url(&self) -> Option<&'static str> {
            Some("https://example.invalid")
        }

        fn build(&self, _spec: &ProviderSpec) -> Result<Arc<dyn LlmProvider>, LlmError> {
            Ok(Arc::new(FakeProvider(self.0)))
        }
    }

    fn spec(kind: &str) -> ProviderSpec {
        ProviderSpec::new(kind, "test-model")
    }

    // 注册过的 kind 必须能构建出 provider，且 get/contains/default_base_url 一致。
    #[test]
    fn a_registered_kind_is_built_into_its_provider() {
        let registry = ProviderRegistry::new().with(Arc::new(FakeFactory("fake")));

        let provider = registry.build(&spec("fake")).expect("build");
        assert_eq!(provider.name(), "fake");
        assert!(registry.contains("fake"));
        assert_eq!(registry.get("fake").expect("factory").kind(), "fake");
        assert_eq!(
            registry.get("fake").expect("factory").default_base_url(),
            Some("https://example.invalid")
        );
    }

    // kinds 与 Debug 输出都按排序后的顺序呈现，保证日志可复现。
    #[test]
    fn kinds_are_sorted_and_stable() {
        let registry = ProviderRegistry::new()
            .with(Arc::new(FakeFactory("zeta")))
            .with(Arc::new(FakeFactory("alpha")));
        assert_eq!(registry.kinds(), vec!["alpha", "zeta"]);
        let debug = format!("{registry:?}");
        assert!(debug.contains("ProviderRegistry"));
        assert!(debug.contains("alpha"));
    }

    // 每个已注册 kind 都要能给出完整元数据：kind、展示名、描述、默认端点与 schema。
    #[test]
    fn a_registered_kind_exposes_metadata_and_config_schema() {
        let registry = ProviderRegistry::new().with(Arc::new(FakeFactory("fake")));
        let metadata = registry.metadata();

        assert_eq!(metadata.len(), 1);
        assert_eq!(metadata[0].kind, "fake");
        assert_eq!(metadata[0].display_name, "Fake Provider");
        assert_eq!(metadata[0].description, "test-only provider");
        assert_eq!(
            metadata[0].default_base_url,
            Some("https://example.invalid")
        );
        assert_eq!(metadata[0].config_schema["type"], "object");
        assert_eq!(
            metadata[0].config_schema["properties"]["kind"]["const"],
            "fake"
        );
        assert_eq!(
            metadata[0].config_schema["properties"]["base_url"]["default"],
            "https://example.invalid"
        );
        assert_eq!(metadata[0].config_schema["additionalProperties"], false);
        assert_eq!(
            metadata[0].config_schema["description"],
            "test-only provider"
        );

        let described = registry.describe(" fake ").expect("trimmed kind resolves");
        assert_eq!(described, metadata[0]);
        assert!(registry.describe("mystery").is_none());
    }

    // 未知 kind：错误里必须列出全部已知 kind，且 validate 与 build 的行为一致。
    #[test]
    fn an_unknown_kind_lists_every_known_kind() {
        let registry = ProviderRegistry::new()
            .with(Arc::new(FakeFactory("deepseek")))
            .with(Arc::new(FakeFactory("anthropic")));

        let error = match registry.build(&spec("mystery")) {
            Ok(_) => panic!("an unknown kind must not build a provider"),
            Err(error) => error,
        };
        match &error {
            LlmError::UnknownProvider { kind, known } => {
                assert_eq!(kind, "mystery");
                assert_eq!(
                    known,
                    &vec!["anthropic".to_string(), "deepseek".to_string()]
                );
            }
            other => panic!("unexpected error: {other}"),
        }
        let rendered = error.to_string();
        assert!(rendered.contains("unknown provider kind"));
        assert!(rendered.contains("mystery"));
        assert!(rendered.contains("anthropic"));
        assert!(rendered.contains("deepseek"));
        assert!(registry.validate(&spec("mystery")).is_err());
        assert!(registry.validate(&spec("deepseek")).is_ok());
    }

    // spec 可 JSON 往返，但 Debug/日志里不能泄露 api key。
    #[test]
    fn a_spec_round_trips_and_hides_its_key() {
        let spec = ProviderSpec::new("deepseek", "deepseek-chat")
            .with_base_url("https://api.deepseek.com")
            .with_api_key("sk-secret")
            .with_option("reasoning", serde_json::json!(true));

        let encoded = serde_json::to_string(&spec).expect("encode");
        let decoded: ProviderSpec = serde_json::from_str(&encoded).expect("decode");
        assert_eq!(decoded, spec);
        assert!(encoded.contains("sk-secret"));

        let debug = format!("{spec:?}");
        assert!(!debug.contains("sk-secret"));
        assert!(debug.contains("<hidden>"));
        assert!(debug.contains("reasoning"));
    }

    // 省略的字段按默认值处理，未知字段则被 deny_unknown_fields 拒绝。
    #[test]
    fn omitted_spec_fields_fall_back_to_defaults() {
        let decoded: ProviderSpec =
            serde_json::from_str(r#"{"kind":"openai","model":"gpt-4o-mini"}"#).expect("decode");
        assert_eq!(decoded.base_url, None);
        assert_eq!(decoded.api_key, None);
        assert!(decoded.options.is_empty());

        let error = serde_json::from_str::<ProviderSpec>(
            r#"{"kind":"openai","model":"gpt-4o-mini","secret":"x"}"#,
        )
        .expect_err("unknown fields are rejected");
        assert!(error.to_string().contains("secret"));
    }
}
