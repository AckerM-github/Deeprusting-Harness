//! bundle：可组合成内核的声明式插件清单。
//!
//! 负责解析严格 TOML、按层合并（后层同 id 视为补丁）、实例化工厂并把 before/after
//! 解析成排序提示；不负责插件行为、服务存储与拓扑排序（见 kernel）。补丁语义：
//! config 按 RFC 7386 merge patch 合并，critical 取或，before/after 仅当后层写了才
//! 替换，inactive 显式写了才替换（可 true 禁用、false 重新启用），位置保持在 id
//! 首次出现处。不变量：未知字段报错，跨层改 plugin 名或同层重复 id 报错；模型对齐
//! Python 参考实现 deeppyro bundle.toml。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use crate::config::merge_patch;
use crate::error::{BundleError, FailureStage, KernelError, Result};
use crate::kernel::{valid_plugin_id, Builder, Kernel};
use crate::plugin::{Mounted, Plugin};

/// 一个解析后的 bundle 文件：有序的插件行列表。
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    /// 插件行，按声明顺序。
    #[serde(default)]
    pub plugins: Vec<BundleEntry>,
}

/// bundle 中的一行插件。
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BundleEntry {
    /// 稳定的插件 id；也是跨层补丁的键。
    pub id: String,
    /// 构建该插件的已注册工厂名。
    pub plugin: String,
    /// 该行所属的工厂族；默认是 tool。
    #[serde(default)]
    pub kind: PluginKind,
    /// 传给工厂的配置；跨层会被合并。
    #[serde(default)]
    pub config: Value,
    /// 本插件必须排在这些 id 之前。
    #[serde(default)]
    pub before: Vec<String>,
    /// 本插件必须排在这些 id 之后。
    #[serde(default)]
    pub after: Vec<String>,
    /// 缺少工厂时是否中止装配；任一层都可以把它置位。
    #[serde(default)]
    pub critical: bool,
    /// 是否暂时停用该行；`None` 继承下层，`Some(true)` 跳过该行，`Some(false)`
    /// 可在后层重新启用。
    #[serde(default)]
    pub inactive: Option<bool>,
}

impl Bundle {
    /// 从 TOML 文本解析一个 bundle。
    ///
    /// # Errors
    ///
    /// 文本不是合法 TOML 或不符合 schema 时返回带 `BundleError::Toml` 的
    /// `KernelError::Bundle`；TOML 错误信息带出错行列号。
    pub fn parse(text: &str) -> Result<Bundle> {
        toml::from_str(text).map_err(|source| BundleError::Toml(source).into())
    }

    /// 把一叠层合并成一个 bundle：同 id 视为补丁。
    ///
    /// 结果保留每个 id 首次出现的位置，并携带合并后的配置。它是 `assemble`
    /// 内部所用分层规则的具体化视图，暴露出来是为了让异步构建插件的宿主也能
    /// 复用同一套合并语义。
    ///
    /// # Errors
    ///
    /// 某一层重复 id，或改变了既有 id 的插件名时，返回带 `BundleError` 的
    /// `KernelError::Bundle`。
    pub fn merged(layers: &[Bundle]) -> Result<Bundle> {
        let plugins = merge_layers(layers)?
            .into_iter()
            .map(|entry| BundleEntry {
                id: entry.id,
                plugin: entry.plugin,
                kind: entry.kind,
                config: entry.config,
                before: entry.before,
                after: entry.after,
                critical: entry.critical,
                inactive: entry.inactive,
            })
            .collect();
        Ok(Bundle { plugins })
    }
}

/// bundle 行所属的工厂族。
///
/// tool 行由预设工具宿主挂载，runtime 行由运行时工厂注册表装配。kind 只选择装配器：
/// 工厂与插件 id 始终是补丁键。
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    /// 工具宿主插件；作为默认值使旧 bundle 仍能解析。
    #[default]
    Tool,
    /// 运行时服务插件。
    Runtime,
}

impl PluginKind {
    /// 在 bundle 文件中使用的稳定拼写。
    pub fn as_str(&self) -> &'static str {
        match self {
            PluginKind::Tool => "tool",
            PluginKind::Runtime => "runtime",
        }
    }
}

/// 一个插件的构造函数，按 bundle 使用的名字注册。
///
/// 工厂负责校验并转换自己的配置段；返回错误时，工厂自身的失败会成为错误源。
pub type Factory = Arc<dyn Fn(&Value) -> Result<Box<dyn Plugin>> + Send + Sync>;

/// 已注册的插件工厂，按名字排序。
#[derive(Clone, Default)]
pub struct Registry {
    factories: BTreeMap<String, Factory>,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("factories", &self.names())
            .finish()
    }
}

impl Registry {
    /// 一个空注册表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 用一个 bundle 可引用的名字注册工厂。
    ///
    /// # Panics
    ///
    /// 名字已注册时 panic。重复注册属于宿主编程错误，不可能来自 bundle 文件，
    /// 因此不建模为可恢复错误。
    pub fn register(&mut self, name: impl Into<String>, factory: Factory) {
        let name = name.into();
        assert!(
            !self.factories.contains_key(&name),
            "plugin factory {name} is registered twice"
        );
        self.factories.insert(name, factory);
    }

    /// 已注册的工厂名，已排序。
    pub fn names(&self) -> Vec<String> {
        self.factories.keys().cloned().collect()
    }

    /// 该名字下是否注册了工厂。
    pub fn contains(&self, name: &str) -> bool {
        self.factories.contains_key(name)
    }

    fn get(&self, name: &str) -> Option<&Factory> {
        self.factories.get(name)
    }
}

/// 所有层合并后的一行条目。
struct Merged {
    id: String,
    plugin: String,
    kind: PluginKind,
    config: Value,
    before: Vec<String>,
    after: Vec<String>,
    critical: bool,
    inactive: Option<bool>,
}

/// 把后层折叠进前层：同 id 即补丁。
fn merge_layers(layers: &[Bundle]) -> Result<Vec<Merged>> {
    let mut merged: Vec<Merged> = Vec::new();
    let mut position: HashMap<String, usize> = HashMap::new();
    for layer in layers {
        let mut seen: HashSet<&str> = HashSet::new();
        for entry in &layer.plugins {
            if !seen.insert(entry.id.as_str()) {
                return Err(BundleError::DuplicateId {
                    id: entry.id.clone(),
                }
                .into());
            }
            match position.get(&entry.id) {
                Some(&index) => {
                    let existing = &mut merged[index];
                    if existing.plugin != entry.plugin {
                        return Err(BundleError::PluginChanged {
                            id: entry.id.clone(),
                            from: existing.plugin.clone(),
                            to: entry.plugin.clone(),
                        }
                        .into());
                    }
                    merge_patch(&mut existing.config, &entry.config);
                    if !entry.before.is_empty() {
                        existing.before = entry.before.clone();
                    }
                    if !entry.after.is_empty() {
                        existing.after = entry.after.clone();
                    }
                    existing.critical |= entry.critical;
                    if entry.inactive.is_some() {
                        existing.inactive = entry.inactive;
                    }
                }
                None => {
                    position.insert(entry.id.clone(), merged.len());
                    merged.push(Merged {
                        id: entry.id.clone(),
                        plugin: entry.plugin.clone(),
                        kind: entry.kind,
                        config: entry.config.clone(),
                        before: entry.before.clone(),
                        after: entry.after.clone(),
                        critical: entry.critical,
                        inactive: entry.inactive,
                    });
                }
            }
        }
    }
    Ok(merged)
}

/// 一个已实例化的插件及其声明的排序提示。
struct Assembled {
    mounted: Mounted,
    /// 包文件里的 `critical` 字段：透传给内核按行决定失败隔离。
    critical: bool,
    before: Vec<&'static str>,
    after: Vec<&'static str>,
}

/// 已完全装配的插件集合，可直接挂载进内核。
pub struct Assembly {
    entries: Vec<Assembled>,
    /// 非关键条目在工厂阶段失败，交给 Builder 按 fail_fast/报告语义处理。
    failures: Vec<(String, FailureStage, String)>,
}

impl std::fmt::Debug for Assembly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Assembly")
            .field("ids", &self.ids())
            .finish()
    }
}

impl Assembly {
    /// 挂载所有已装配插件（连同排序提示），并把 builder 交还，以便继续 mount
    /// 或直接 build。
    ///
    /// 提示会变成 `Builder::order_hint` 调用，因此 builder 的拓扑排序会把它和
    /// requires 一起考虑。
    pub fn mount_into(self, builder: Builder) -> Builder {
        let mut builder = builder;
        for (id, stage, error) in self.failures {
            builder = builder.record_failure(id, false, stage, error);
        }
        for entry in self.entries {
            // critical 是包文件语义，只有经由 bundle 装配的插件才带上它；内核
            // 在 fail_fast(false) 时据此决定中止还是记失败继续。
            builder = builder.mount_critical(entry.mounted, entry.critical);
            for target in entry.before {
                builder = builder.order_hint(target, "");
            }
            for target in entry.after {
                builder = builder.order_hint("", target);
            }
        }
        builder
    }

    /// 用这份装配结果构建内核。
    pub fn build(self) -> Result<Kernel> {
        self.mount_into(Builder::default()).build()
    }

    /// 按组合顺序返回已装配插件的 id：即各层中 id 首次出现的顺序，尚未做依赖
    /// 排序；补丁保持原位置。
    pub fn ids(&self) -> Vec<&'static str> {
        self.entries
            .iter()
            .map(|entry| entry.mounted.plugin.id())
            .collect()
    }
}

/// 合并各层、实例化工厂、校验 id 并准备排序提示。
///
/// 层从宽到窄排列，后层覆盖前层。
///
/// # Errors
///
/// 返回携带 `BundleError` 的 `KernelError::Bundle`，覆盖：TOML 格式错误、跨层
/// 改动插件工厂、id 非法或与工厂返回的 id 不一致、critical 行缺少工厂（非
/// critical 行缺少工厂只告警并跳过该插件）、工厂拒绝其配置、排序提示指向装配
/// 中不存在的插件。
pub fn assemble(registry: &Registry, layers: &[Bundle]) -> Result<Assembly> {
    let merged = merge_layers(layers)?;
    let mut instantiated: Vec<(Mounted, Merged)> = Vec::with_capacity(merged.len());
    let mut static_ids: HashMap<String, &'static str> = HashMap::new();
    let mut failures: Vec<(String, FailureStage, String)> = Vec::new();

    for entry in merged {
        if entry.inactive == Some(true) {
            continue;
        }
        if !valid_plugin_id(&entry.id) {
            let error = KernelError::Bundle(BundleError::InvalidId {
                id: entry.id.clone(),
            });
            if entry.critical {
                return Err(error);
            }
            failures.push((entry.id, FailureStage::Factory, error.to_string()));
            continue;
        }
        let Some(factory) = registry.get(&entry.plugin) else {
            let error = KernelError::Bundle(BundleError::MissingFactory {
                id: entry.id.clone(),
                plugin: entry.plugin.clone(),
            });
            if entry.critical {
                return Err(error);
            }
            tracing::warn!(
                plugin = entry.id.as_str(),
                factory = entry.plugin.as_str(),
                "skipping non-critical plugin: no factory registered"
            );
            failures.push((entry.id, FailureStage::Factory, error.to_string()));
            continue;
        };
        let plugin = match factory(&entry.config) {
            Ok(plugin) => plugin,
            Err(source) => {
                let error = KernelError::Bundle(BundleError::Factory {
                    id: entry.id.clone(),
                    source: Box::new(source),
                });
                if entry.critical {
                    return Err(error);
                }
                failures.push((entry.id, FailureStage::Factory, error.to_string()));
                continue;
            }
        };
        let actual = plugin.id();
        if actual != entry.id {
            let error = KernelError::Bundle(BundleError::IdMismatch {
                declared: entry.id.clone(),
                actual: actual.to_string(),
            });
            if entry.critical {
                return Err(error);
            }
            failures.push((entry.id, FailureStage::Factory, error.to_string()));
            continue;
        }
        static_ids.insert(entry.id.clone(), actual);
        instantiated.push((
            Mounted {
                plugin,
                config: entry.config.clone(),
            },
            entry,
        ));
    }

    // 排序提示只能指向确实在装配结果里的插件；指向被跳过或从未声明的目标
    // 属于错误，不能静默忽略。
    let mut entries = Vec::with_capacity(instantiated.len());
    for (mounted, entry) in instantiated {
        let mut before = Vec::with_capacity(entry.before.len());
        for target in &entry.before {
            let resolved =
                static_ids
                    .get(target)
                    .copied()
                    .ok_or_else(|| BundleError::UnknownOrderTarget {
                        id: entry.id.clone(),
                        target: target.clone(),
                    })?;
            before.push(resolved);
        }
        let mut after = Vec::with_capacity(entry.after.len());
        for target in &entry.after {
            let resolved =
                static_ids
                    .get(target)
                    .copied()
                    .ok_or_else(|| BundleError::UnknownOrderTarget {
                        id: entry.id.clone(),
                        target: target.clone(),
                    })?;
            after.push(resolved);
        }
        entries.push(Assembled {
            mounted,
            critical: entry.critical,
            before,
            after,
        });
    }

    Ok(Assembly { entries, failures })
}

#[cfg(test)]
mod tests {
    //! bundle 解析、分层补丁、工厂装配与排序提示的测试。
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;
    use crate::ctx::Ctx;
    use crate::error::{FailureStage, KernelError};
    use crate::service::ServiceKey;

    struct Simple {
        id: &'static str,
        requires: &'static [ServiceKey],
        provides: &'static [ServiceKey],
    }

    impl Plugin for Simple {
        fn id(&self) -> &'static str {
            self.id
        }

        fn requires(&self) -> &'static [ServiceKey] {
            self.requires
        }

        fn provides(&self) -> &'static [ServiceKey] {
            self.provides
        }

        fn apply(&self, _ctx: &Ctx, _config: &Value) -> Result<()> {
            Ok(())
        }
    }

    fn plugin(id: &'static str) -> Box<dyn Plugin> {
        Box::new(Simple {
            id,
            requires: &[],
            provides: &[],
        })
    }

    fn factory(id: &'static str) -> Factory {
        Arc::new(move |_config: &Value| Ok(plugin(id)))
    }

    fn requiring_factory(id: &'static str, requires: &'static [ServiceKey]) -> Factory {
        Arc::new(move |_config: &Value| {
            Ok(Box::new(Simple {
                id,
                requires,
                provides: &[],
            }) as Box<dyn Plugin>)
        })
    }

    fn providing_factory(id: &'static str, provides: &'static [ServiceKey]) -> Factory {
        Arc::new(move |_config: &Value| {
            Ok(Box::new(Simple {
                id,
                requires: &[],
                provides,
            }) as Box<dyn Plugin>)
        })
    }

    fn failing_factory(service: &'static str) -> Factory {
        Arc::new(move |_config: &Value| -> Result<Box<dyn Plugin>> {
            Err(KernelError::MissingService { service })
        })
    }

    fn recording_factory(id: &'static str, seen: Arc<Mutex<Vec<Value>>>) -> Factory {
        Arc::new(move |config: &Value| {
            seen.lock()
                .expect("config recorder lock")
                .push(config.clone());
            Ok(plugin(id))
        })
    }

    fn parse(text: &str) -> Bundle {
        Bundle::parse(text).expect("bundle parses")
    }

    fn registry(factories: Vec<(&'static str, Factory)>) -> Registry {
        let mut registry = Registry::new();
        for (name, factory) in factories {
            registry.register(name, factory);
        }
        registry
    }

    // ---- TOML 解析、默认值与分层合并 ----
    #[test]
    fn parses_rows_and_applies_defaults() {
        let bundle = parse(
            r#"
[[plugins]]
id = "kernel"
plugin = "kernel"

[[plugins]]
id = "sessions"
plugin = "sessions"
critical = true
before = ["llm"]
after = ["kernel"]

[plugins.config]
store = "sqlite"
"#,
        );

        assert_eq!(bundle.plugins.len(), 2);
        let kernel = &bundle.plugins[0];
        assert_eq!(kernel.id, "kernel");
        assert_eq!(kernel.plugin, "kernel");
        assert_eq!(kernel.config, Value::Null);
        assert!(kernel.before.is_empty());
        assert!(kernel.after.is_empty());
        assert!(!kernel.critical);
        assert_eq!(kernel.kind, PluginKind::Tool);

        let sessions = &bundle.plugins[1];
        assert!(sessions.critical);
        assert_eq!(sessions.before, ["llm"]);
        assert_eq!(sessions.after, ["kernel"]);
        assert_eq!(sessions.config, json!({"store": "sqlite"}));
    }

    #[test]
    fn parses_runtime_kind() {
        let bundle = parse(
            r#"
[[plugins]]
id = "runtime-provider"
plugin = "runtime-provider"
kind = "runtime"

[[plugins]]
id = "tool-fs"
plugin = "fs"
kind = "tool"

[[plugins]]
id = "legacy"
plugin = "fs"
"#,
        );

        assert_eq!(bundle.plugins[0].kind, PluginKind::Runtime);
        assert_eq!(bundle.plugins[0].kind.as_str(), "runtime");
        assert_eq!(bundle.plugins[1].kind, PluginKind::Tool);
        assert_eq!(bundle.plugins[2].kind, PluginKind::Tool);
        assert_eq!(bundle.plugins[2].kind.as_str(), "tool");
    }

    #[test]
    fn merged_keeps_first_kind_and_patches_config() {
        let core = parse(
            r#"
[[plugins]]
id = "runtime-policy"
plugin = "runtime-policy"
kind = "runtime"

[plugins.config]
approval = "ask"
"#,
        );
        // A patch layer omits kind; the default must not flip the row to tool.
        let overlay = parse(
            r#"
[[plugins]]
id = "runtime-policy"
plugin = "runtime-policy"

[plugins.config]
approval = "deny"
"#,
        );

        let merged = Bundle::merged(&[core, overlay]).expect("layers merge");
        assert_eq!(merged.plugins.len(), 1);
        let row = &merged.plugins[0];
        assert_eq!(row.id, "runtime-policy");
        assert_eq!(row.kind, PluginKind::Runtime);
        assert_eq!(row.config, json!({"approval": "deny"}));
    }

    #[test]
    fn merged_folds_layers_and_keeps_position() {
        let core = parse(
            r#"
[[plugins]]
id = "a"
plugin = "one"

[[plugins]]
id = "b"
plugin = "two"
"#,
        );
        let overlay = parse(
            r#"
[[plugins]]
id = "a"
plugin = "one"
critical = true

[[plugins]]
id = "c"
plugin = "three"
"#,
        );

        let merged = Bundle::merged(&[core, overlay]).expect("layers merge");
        let ids: Vec<&str> = merged.plugins.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
        assert!(merged.plugins[0].critical);
        assert!(!merged.plugins[1].critical);
    }

    #[test]
    fn merged_inactive_is_a_tri_state_patch() {
        let core = parse(
            r#"
[[plugins]]
id = "a"
plugin = "one"
"#,
        );
        let disabled = parse(
            r#"
[[plugins]]
id = "a"
plugin = "one"
inactive = true
"#,
        );
        let untouched = parse(
            r#"
[[plugins]]
id = "a"
plugin = "one"
critical = true
"#,
        );
        let enabled = parse(
            r#"
[[plugins]]
id = "a"
plugin = "one"
inactive = false
"#,
        );

        let merged = Bundle::merged(&[core.clone(), disabled.clone()]).expect("disable merge");
        assert_eq!(merged.plugins[0].inactive, Some(true));
        let merged =
            Bundle::merged(&[core.clone(), disabled.clone(), untouched]).expect("inherit merge");
        assert_eq!(merged.plugins[0].inactive, Some(true));
        let merged = Bundle::merged(&[core, disabled, enabled]).expect("re-enable merge");
        assert_eq!(merged.plugins[0].inactive, Some(false));
    }

    #[test]
    fn assemble_skips_inactive_rows_even_when_critical() {
        let layers = parse(
            r#"
[[plugins]]
id = "off"
plugin = "missing-factory"
critical = true
inactive = true
"#,
        );

        let assembly =
            assemble(&registry(Vec::new()), &[layers]).expect("inactive row needs no factory");
        assert!(
            assembly.ids().is_empty(),
            "inactive row must not be mounted"
        );
    }

    // ---- 严格 schema 与解析错误 ----
    #[test]
    fn rejects_unknown_fields() {
        let error = Bundle::parse("[[plugins]]\nid = \"a\"\nplugin = \"a\"\nbogus = true\n")
            .expect_err("unknown field must be rejected");

        assert!(matches!(error, KernelError::Bundle(BundleError::Toml(_))));
        let message = error.to_string();
        assert!(message.contains("bogus"), "{message}");
        assert!(message.contains("line"), "{message}");
    }

    #[test]
    fn rejects_rows_missing_required_fields() {
        let error = Bundle::parse("[[plugins]]\nid = \"a\"\n")
            .expect_err("a row without a plugin name must be rejected");
        assert!(matches!(error, KernelError::Bundle(BundleError::Toml(_))));
    }

    // ---- 跨层补丁、缺失工厂与 id 校验 ----
    #[test]
    fn later_layers_patch_config_and_keep_position() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let registry = registry(vec![
            ("thing", recording_factory("a", Arc::clone(&seen))),
            ("other", factory("b")),
            ("third", factory("c")),
        ]);
        let core = parse(
            r#"
[[plugins]]
id = "a"
plugin = "thing"

[plugins.config]
scalar = 1
list = [1, 2]
[plugins.config.nested]
x = 1
y = 2

[[plugins]]
id = "b"
plugin = "other"
"#,
        );
        let overlay = parse(
            r#"
[[plugins]]
id = "a"
plugin = "thing"
[plugins.config]
scalar = 2
[plugins.config.nested]
y = 3
z = 4

[[plugins]]
id = "c"
plugin = "third"
"#,
        );

        let assembly = assemble(&registry, &[core, overlay]).expect("layers assemble");
        assert_eq!(assembly.ids(), ["a", "b", "c"]);
        assert_eq!(
            assembly.build().expect("kernel builds").applied(),
            ["a", "b", "c"]
        );
        assert_eq!(
            seen.lock().expect("config recorder lock").as_slice(),
            [json!({
                "scalar": 2,
                "list": [1, 2],
                "nested": {"x": 1, "y": 3, "z": 4},
            })]
        );
    }

    #[test]
    fn non_critical_missing_factory_is_reported_and_skipped() {
        let registry = registry(vec![("known", factory("kept"))]);
        let layers = [parse(
            r#"
[[plugins]]
id = "ghost"
plugin = "nowhere"

[[plugins]]
id = "kept"
plugin = "known"
"#,
        )];

        let assembly = assemble(&registry, &layers).expect("planning defers the missing plugin");
        assert_eq!(assembly.ids(), ["kept"]);
        let (result, report) = assembly
            .mount_into(Builder::default().fail_fast(false))
            .build_report();
        let kernel = result.expect("fail_fast(false) tolerates a non-critical factory failure");
        assert_eq!(kernel.applied(), ["kept"]);
        let failure = report
            .failed
            .iter()
            .find(|failure| failure.id == "ghost")
            .expect("the missing factory is reported");
        assert_eq!(failure.stage, FailureStage::Factory);
        assert!(failure.error.contains("nowhere"), "{}", failure.error);
    }

    #[test]
    fn critical_missing_factory_aborts() {
        let layers = [parse(
            r#"
[[plugins]]
id = "ghost"
plugin = "nowhere"
critical = true
"#,
        )];

        match assemble(&Registry::new(), &layers).expect_err("critical factory must abort") {
            KernelError::Bundle(BundleError::MissingFactory { id, plugin }) => {
                assert_eq!(id, "ghost");
                assert_eq!(plugin, "nowhere");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn plugin_changed_across_layers_is_rejected() {
        let registry = registry(vec![("one", factory("a")), ("two", factory("a"))]);
        let core = parse("[[plugins]]\nid = \"a\"\nplugin = \"one\"\n");
        let overlay = parse("[[plugins]]\nid = \"a\"\nplugin = \"two\"\n");

        match assemble(&registry, &[core, overlay]).expect_err("plugin name must not change") {
            KernelError::Bundle(BundleError::PluginChanged { id, from, to }) => {
                assert_eq!(id, "a");
                assert_eq!(from, "one");
                assert_eq!(to, "two");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn id_mismatch_is_rejected() {
        let registry = registry(vec![("renamed", factory("actual"))]);
        let layers = [parse(
            "[[plugins]]\nid = \"declared\"\nplugin = \"renamed\"\ncritical = true\n",
        )];

        match assemble(&registry, &layers).expect_err("declared id must match the plugin") {
            KernelError::Bundle(BundleError::IdMismatch { declared, actual }) => {
                assert_eq!(declared, "declared");
                assert_eq!(actual, "actual");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn invalid_id_is_rejected() {
        let registry = registry(vec![("known", factory("bad-id"))]);
        let layers = [parse(
            "[[plugins]]\nid = \"Bad\"\nplugin = \"known\"\ncritical = true\n",
        )];

        match assemble(&registry, &layers).expect_err("invalid id must be rejected") {
            KernelError::Bundle(BundleError::InvalidId { id }) => assert_eq!(id, "Bad"),
            other => panic!("unexpected {other:?}"),
        }
    }

    // ---- 排序提示与依赖环 ----
    #[test]
    fn after_hints_override_declaration_order() {
        let registry = registry(vec![
            ("a", factory("a")),
            ("b", factory("b")),
            ("c", factory("c")),
        ]);
        let layers = [parse(
            r#"
[[plugins]]
id = "c"
plugin = "c"
after = ["b"]

[[plugins]]
id = "b"
plugin = "b"
after = ["a"]

[[plugins]]
id = "a"
plugin = "a"
"#,
        )];

        let assembly = assemble(&registry, &layers).expect("hints assemble");
        assert_eq!(assembly.ids(), ["c", "b", "a"]);
        assert_eq!(
            assembly.build().expect("kernel builds").applied(),
            ["a", "b", "c"]
        );
    }

    #[test]
    fn before_hints_override_declaration_order() {
        let registry = registry(vec![("a", factory("a")), ("b", factory("b"))]);
        let layers = [parse(
            r#"
[[plugins]]
id = "a"
plugin = "a"

[[plugins]]
id = "b"
plugin = "b"
before = ["a"]
"#,
        )];

        let kernel = assemble(&registry, &layers)
            .expect("hints assemble")
            .build()
            .expect("kernel builds");
        assert_eq!(kernel.applied(), ["b", "a"]);
    }

    #[test]
    fn unknown_order_target_is_rejected() {
        let registry = registry(vec![("a", factory("a"))]);
        let layers = [parse(
            "[[plugins]]\nid = \"a\"\nplugin = \"a\"\nafter = [\"nope\"]\n",
        )];

        match assemble(&registry, &layers).expect_err("hint target must exist") {
            KernelError::Bundle(BundleError::UnknownOrderTarget { id, target }) => {
                assert_eq!(id, "a");
                assert_eq!(target, "nope");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn contradictory_hints_are_cycles() {
        let registry = registry(vec![("a", factory("a")), ("b", factory("b"))]);
        let layers = [parse(
            r#"
[[plugins]]
id = "a"
plugin = "a"
after = ["b"]

[[plugins]]
id = "b"
plugin = "b"
after = ["a"]
"#,
        )];

        let error = assemble(&registry, &layers)
            .expect("assembly only plans the order")
            .build()
            .expect_err("contradictory hints must cycle");

        match error {
            KernelError::Cycle(id) => assert!(id == "a" || id == "b", "{id}"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn hint_conflicting_with_requires_is_a_cycle() {
        struct SvcB;
        const SVC_B: ServiceKey = ServiceKey::of::<SvcB>("b");

        let registry = registry(vec![
            ("needs-b", requiring_factory("a", &[SVC_B])),
            ("b", providing_factory("b", &[SVC_B])),
        ]);
        let layers = [parse(
            r#"
[[plugins]]
id = "a"
plugin = "needs-b"

[[plugins]]
id = "b"
plugin = "b"
after = ["a"]
"#,
        )];

        let error = assemble(&registry, &layers)
            .expect("assembly only plans the order")
            .build()
            .expect_err("a hint must not contradict requires");

        assert!(matches!(error, KernelError::Cycle(_)), "{error:?}");
    }

    // ---- critical 取或、工厂错误包装与注册表行为 ----
    #[test]
    fn critical_is_or_ed_across_layers() {
        let core = parse("[[plugins]]\nid = \"ghost\"\nplugin = \"nowhere\"\n");
        let overlay = parse("[[plugins]]\nid = \"ghost\"\nplugin = \"nowhere\"\ncritical = true\n");

        let skipped = assemble(&Registry::new(), std::slice::from_ref(&core))
            .expect("a non-critical missing factory is skipped");
        assert!(skipped.ids().is_empty());

        match assemble(&Registry::new(), &[core, overlay]).expect_err("critical must be or-ed") {
            KernelError::Bundle(BundleError::MissingFactory { id, .. }) => assert_eq!(id, "ghost"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn factory_error_is_wrapped_with_the_entry_id() {
        let registry = registry(vec![("picky", failing_factory("config"))]);
        let layers = [parse(
            "[[plugins]]\nid = \"picky-entry\"\nplugin = \"picky\"\ncritical = true\n",
        )];

        match assemble(&registry, &layers).expect_err("factory failure must abort") {
            KernelError::Bundle(BundleError::Factory { id, source }) => {
                assert_eq!(id, "picky-entry");
                assert!(source.to_string().contains("config"), "{source}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn non_critical_factory_error_is_deferred_to_the_build_report() {
        let registry = registry(vec![
            ("picky", failing_factory("config")),
            ("kept", factory("kept")),
        ]);
        let layers = [parse(
            r#"
[[plugins]]
id = "picky-entry"
plugin = "picky"

[[plugins]]
id = "kept"
plugin = "kept"
"#,
        )];

        let assembly =
            assemble(&registry, &layers).expect("non-critical factory errors are deferred");
        let (result, report) = assembly
            .mount_into(Builder::default().fail_fast(false))
            .build_report();
        let kernel = result.expect("fail_fast(false) tolerates the factory error");
        assert_eq!(kernel.applied(), ["kept"]);
        let failure = report
            .failed
            .iter()
            .find(|failure| failure.id == "picky-entry")
            .expect("picky-entry is reported as failed");
        assert_eq!(failure.stage, FailureStage::Factory);
        assert!(failure.error.contains("config"), "{}", failure.error);
    }

    #[test]
    fn registry_names_and_contains_are_sorted() {
        let mut registry = Registry::new();
        registry.register("b", factory("b"));
        registry.register("a", factory("a"));

        assert_eq!(registry.names(), ["a", "b"]);
        assert!(registry.contains("a"));
        assert!(!registry.contains("c"));

        let clone = registry.clone();
        assert_eq!(clone.names(), ["a", "b"]);
    }

    #[test]
    #[should_panic(expected = "registered twice")]
    fn duplicate_factory_registration_panics() {
        let mut registry = Registry::new();
        registry.register("a", factory("a"));
        registry.register("a", factory("a"));
    }

    #[test]
    fn duplicate_id_in_one_layer_is_rejected() {
        let registry = registry(vec![("a", factory("a"))]);
        let layers = [parse(
            r#"
[[plugins]]
id = "a"
plugin = "a"

[[plugins]]
id = "a"
plugin = "a"
"#,
        )];

        match assemble(&registry, &layers).expect_err("one layer must not repeat an id") {
            KernelError::Bundle(BundleError::DuplicateId { id }) => assert_eq!(id, "a"),
            other => panic!("unexpected {other:?}"),
        }
    }
}
