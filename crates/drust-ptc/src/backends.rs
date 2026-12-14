//! PTC 的 CodeRunner 后端注册：按名字选择程序执行环境。
//!
//! 负责：把后端名（如 `node`）映射到构造 [`CodeRunner`] 的工厂，并记录已注册
//! 的后端清单供报错使用。不负责：读取预设行配置（由 `runtime-ptc` 行解析后把
//! 后端名交进来）、执行程序本身、审批与沙箱。
//!
//! 关键不变量：默认注册表只有内置 `node`；未注册的后端一律返回 `None`，绝不
//! 静默回退到 node。后端工厂只在被选中时才构造，所以关闭 PTC 的装配不会探测
//! 本机 node。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use crate::node::NodeRunner;
use crate::CodeRunner;

/// 一种 [`CodeRunner`] 后端的工厂。
pub trait CodeRunnerFactory: Send + Sync {
    /// 后端名；与 `runtime-ptc` 行的 `backend` 配置一致（例如 `node`）。
    fn kind(&self) -> &str;

    /// 构造该后端的一个 runner。
    fn build(&self) -> Arc<dyn CodeRunner>;
}

/// 内置的 node 后端工厂：构造 [`NodeRunner`] 时探测一次本机 node。
pub struct NodeRunnerFactory;

impl CodeRunnerFactory for NodeRunnerFactory {
    fn kind(&self) -> &str {
        "node"
    }

    fn build(&self) -> Arc<dyn CodeRunner> {
        Arc::new(NodeRunner::new())
    }
}

/// 后端名到工厂的注册表。
///
/// 克隆共享同一组后端；同名注册以后注册的工厂为准，便于测试或嵌入方替换某个
/// 后端实现而不改 runtime 逻辑。
#[derive(Clone)]
pub struct CodeRunnerRegistry {
    factories: BTreeMap<String, Arc<dyn CodeRunnerFactory>>,
}

impl CodeRunnerRegistry {
    /// 空注册表：没有任何后端，任何 `build` 都返回 `None`。
    pub fn new() -> Self {
        Self {
            factories: BTreeMap::new(),
        }
    }

    /// 只含内置 `node` 后端的注册表。
    pub fn builtin() -> Self {
        Self::new().with(Arc::new(NodeRunnerFactory))
    }

    /// 注册（或替换）一个后端工厂。
    pub fn with(mut self, factory: Arc<dyn CodeRunnerFactory>) -> Self {
        self.register(factory);
        self
    }

    /// 注册（或替换）一个后端工厂；同名时后注册的生效。
    pub fn register(&mut self, factory: Arc<dyn CodeRunnerFactory>) {
        self.factories.insert(factory.kind().to_string(), factory);
    }

    /// 已注册的后端名，按字典序。
    pub fn kinds(&self) -> Vec<&str> {
        self.factories.keys().map(String::as_str).collect()
    }

    /// 按名字构造 runner；未注册返回 `None`，不回退到任何其它后端。
    pub fn build(&self, kind: &str) -> Option<Arc<dyn CodeRunner>> {
        self.factories.get(kind).map(|factory| factory.build())
    }
}

impl Default for CodeRunnerRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl fmt::Debug for CodeRunnerRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeRunnerRegistry")
            .field("kinds", &self.kinds())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;

    use serde_json::Value;

    use super::{CodeRunnerFactory, CodeRunnerRegistry};
    use crate::{CodeResult, CodeRunner, PtcError, ToolBridge, ToolReply};

    /// 测试用桥：程序不调工具，任何调用都按工具不允许处理。
    struct NeverBridge;

    #[async_trait]
    impl ToolBridge for NeverBridge {
        async fn call_tool(&self, name: &str, _arguments: Value) -> crate::Result<ToolReply> {
            Err(PtcError::ToolNotAllowed(name.to_string()))
        }
    }

    /// 返回固定输出的假 runner；用来证明注册表选中了替换后的后端。
    struct FixedRunner {
        output: &'static str,
    }

    #[async_trait]
    impl CodeRunner for FixedRunner {
        async fn run(
            &self,
            _code: &str,
            _bridge: Arc<dyn ToolBridge>,
        ) -> crate::Result<CodeResult> {
            Ok(CodeResult {
                output: self.output.to_string(),
                error: None,
                tool_calls: 0,
            })
        }
    }

    struct FixedFactory {
        kind: &'static str,
        output: &'static str,
    }

    impl CodeRunnerFactory for FixedFactory {
        fn kind(&self) -> &str {
            self.kind
        }

        fn build(&self) -> Arc<dyn CodeRunner> {
            Arc::new(FixedRunner {
                output: self.output,
            })
        }
    }

    // 内置注册表只提供 node：后端名不会凭空多出别的实现。
    #[test]
    fn the_builtin_registry_only_offers_node() {
        let registry = CodeRunnerRegistry::builtin();
        assert_eq!(registry.kinds(), vec!["node"]);
        assert!(registry.build("node").is_some());
    }

    // 未注册的后端返回 None，绝不回退到其它后端。
    #[test]
    fn an_unknown_backend_is_not_built() {
        let registry = CodeRunnerRegistry::builtin();
        assert!(registry.build("fs").is_none());
        assert!(registry.build("").is_none());
    }

    // 同名注册替换默认后端：选 node 时拿到的就是新工厂构造的 runner。
    #[tokio::test]
    async fn registering_a_factory_replaces_the_backend_for_that_name() {
        let registry = CodeRunnerRegistry::builtin().with(Arc::new(FixedFactory {
            kind: "node",
            output: "replaced",
        }));
        let runner = registry.build("node").expect("node is still registered");
        let result = runner
            .run("return 1;", Arc::new(NeverBridge))
            .await
            .expect("fixed runner never fails");
        assert_eq!(result.output, "replaced");
    }

    // 新增后端不需要改注册表以外的任何代码。
    #[test]
    fn a_registered_backend_is_listed_and_selectable() {
        let registry = CodeRunnerRegistry::new().with(Arc::new(FixedFactory {
            kind: "fake",
            output: "fake",
        }));
        assert_eq!(registry.kinds(), vec!["fake"]);
        assert!(registry.build("fake").is_some());
        assert!(registry.build("node").is_none());
    }
}
