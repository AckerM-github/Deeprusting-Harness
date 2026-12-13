//! Provider selection: a declarative spec and a kind-to-factory registry.
//!
//! The spec is the configuration boundary: it says which provider to talk to
//! and carries the credentials, but nothing in it knows how any vendor's wire
//! format looks. A [ProviderFactory] registered under a kind turns the spec
//! into a concrete [crate::LlmProvider], and a [ProviderRegistry] maps kinds to
//! factories so callers can switch provider with configuration only.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::LlmError;
use crate::provider::LlmProvider;

/// Which provider to build and how to reach it.
///
/// Construct one with [ProviderSpec::new] and the with_* helpers; it is also
/// the serialised form used by configuration files. The api key is
/// deliberately hidden from [fmt::Debug] so a spec can be logged.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSpec {
    /// Registry kind, e.g. deepseek, anthropic, or openai.
    pub kind: String,
    /// Model id sent to the provider.
    pub model: String,
    /// Endpoint override; each kind has its own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Credential; each factory falls back to its own environment variable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Vendor-specific extras the factory may read; unknown keys are ignored
    /// by factories that do not use them.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub options: serde_json::Map<String, serde_json::Value>,
}

impl ProviderSpec {
    /// A spec for kind and model with no endpoint or credential yet.
    pub fn new(kind: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            model: model.into(),
            base_url: None,
            api_key: None,
            options: serde_json::Map::new(),
        }
    }

    /// Override the endpoint.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Set the credential.
    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    /// Add a vendor-specific option.
    pub fn with_option(mut self, name: impl Into<String>, value: serde_json::Value) -> Self {
        self.options.insert(name.into(), value);
        self
    }

    /// Whether the spec names kind (trimmed comparison).
    pub fn is_kind(&self, kind: &str) -> bool {
        self.kind.trim() == kind
    }
}

impl fmt::Debug for ProviderSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderSpec")
            .field("kind", &self.kind)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<hidden>"))
            .field("options", &self.options.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Builds one kind of provider from a [ProviderSpec].
pub trait ProviderFactory: Send + Sync {
    /// Registry key and the provider name used in logs.
    fn kind(&self) -> &'static str;

    /// Endpoint used when the spec does not override it.
    fn default_base_url(&self) -> Option<&'static str> {
        None
    }

    /// Build the provider.
    fn build(&self, spec: &ProviderSpec) -> Result<Arc<dyn LlmProvider>, LlmError>;
}

/// Kind-to-factory table.
///
/// Registration order does not matter: [Self::kinds] is sorted, which also
/// makes the known-kinds list in [LlmError::UnknownProvider] stable.
#[derive(Default)]
pub struct ProviderRegistry {
    factories: BTreeMap<&'static str, Arc<dyn ProviderFactory>>,
}

impl ProviderRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a factory, replacing an existing one with the same kind.
    pub fn register(&mut self, factory: Arc<dyn ProviderFactory>) -> &mut Self {
        self.factories.insert(factory.kind(), factory);
        self
    }

    /// Builder form of [Self::register].
    pub fn with(mut self, factory: Arc<dyn ProviderFactory>) -> Self {
        self.register(factory);
        self
    }

    /// The factory registered for kind, if any.
    pub fn get(&self, kind: &str) -> Option<Arc<dyn ProviderFactory>> {
        self.factories.get(kind.trim()).cloned()
    }

    /// Whether kind is registered.
    pub fn contains(&self, kind: &str) -> bool {
        self.factories.contains_key(kind.trim())
    }

    /// Every registered kind, sorted.
    pub fn kinds(&self) -> Vec<&'static str> {
        self.factories.keys().copied().collect()
    }

    /// Build the provider named by spec, or fail with
    /// [LlmError::UnknownProvider] listing the known kinds.
    pub fn build(&self, spec: &ProviderSpec) -> Result<Arc<dyn LlmProvider>, LlmError> {
        let factory = self.factory(spec)?;
        factory.build(spec)
    }

    /// Check that spec.kind is known without building anything.
    pub fn validate(&self, spec: &ProviderSpec) -> Result<(), LlmError> {
        self.factory(spec).map(|_| ())
    }

    fn factory(&self, spec: &ProviderSpec) -> Result<Arc<dyn ProviderFactory>, LlmError> {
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
