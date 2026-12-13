//! Bundles: declarative plugin lists that compose into a kernel.
//!
//! A bundle is the data half of a product variant. It names plugin factories
//! and their configuration; higher layers patch lower ones instead of branching
//! code. The layering order is: core bundle, user bundles, explicit patches.
//! A plugin id that appears again in a later layer is a patch: its config is
//! merged (RFC 7386 merge patch), its critical flag is or-ed, its before/after
//! lists are replaced only when the later layer names some, and its position
//! stays where the id first appeared.
//!
//! The model mirrors the Python reference (deeppyro bundle.toml). Row fields
//! are id, plugin, kind, config, before, after and critical; every bundle file
//! is strict, so an unknown field is rejected with a TOML error carrying line
//! and column information.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use crate::config::merge_patch;
use crate::error::{BundleError, Result};
use crate::kernel::{valid_plugin_id, Builder, Kernel};
use crate::plugin::{Mounted, Plugin};

/// A parsed bundle file: an ordered list of plugin rows.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    /// Plugin rows, in declaration order.
    #[serde(default)]
    pub plugins: Vec<BundleEntry>,
}

/// One plugin row in a bundle.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BundleEntry {
    /// Stable plugin id; also the patch key across layers.
    pub id: String,
    /// Name of the registered factory that builds this plugin.
    pub plugin: String,
    /// Which factory family this row belongs to; defaults to tool.
    #[serde(default)]
    pub kind: PluginKind,
    /// Configuration passed to the factory; patched across layers.
    #[serde(default)]
    pub config: Value,
    /// Ids this plugin must be applied before.
    #[serde(default)]
    pub before: Vec<String>,
    /// Ids this plugin must be applied after.
    #[serde(default)]
    pub after: Vec<String>,
    /// Whether a missing factory aborts assembly. Any layer can raise it.
    #[serde(default)]
    pub critical: bool,
}

impl Bundle {
    /// Parse a bundle from TOML text.
    ///
    /// # Errors
    ///
    /// Returns KernelError::Bundle with BundleError::Toml when the text is not
    /// valid TOML or does not match the schema. The TOML message names the
    /// offending line and column.
    pub fn parse(text: &str) -> Result<Bundle> {
        toml::from_str(text).map_err(|source| BundleError::Toml(source).into())
    }

    /// Fold a stack of layers into one bundle: same id means patch.
    ///
    /// The result keeps the position of the first occurrence of every id and
    /// carries the patched configuration. It is the materialized view of the
    /// layering rules that `assemble` applies internally, exposed so hosts that
    /// build plugins asynchronously can reuse the merge semantics.
    ///
    /// # Errors
    ///
    /// Returns KernelError::Bundle with a BundleError when a layer repeats an
    /// id or changes the plugin name of an existing id.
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
            })
            .collect();
        Ok(Bundle { plugins })
    }
}

/// The factory family a bundle row belongs to.
///
/// Tool rows are mounted by the preset tool host; runtime rows are assembled by
/// the runtime factory registry. The kind only selects the assembler: factories
/// and plugin ids remain the patch key.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    /// A tool host plugin; the default so legacy bundles keep parsing.
    #[default]
    Tool,
    /// A runtime service plugin.
    Runtime,
}

impl PluginKind {
    /// Stable spelling used in bundle files.
    pub fn as_str(&self) -> &'static str {
        match self {
            PluginKind::Tool => "tool",
            PluginKind::Runtime => "runtime",
        }
    }
}

/// A constructor for one plugin, keyed by the name bundles use.
///
/// The factory validates and converts its configuration section; returning an
/// error keeps the factory's own failure as the error source.
pub type Factory = Arc<dyn Fn(&Value) -> Result<Box<dyn Plugin>> + Send + Sync>;

/// Registered plugin factories, sorted by name.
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
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a factory under a name bundles can reference.
    ///
    /// # Panics
    ///
    /// Panics when the name is already registered. Duplicate registrations are
    /// a host programming error and cannot come from a bundle file, so they are
    /// not modelled as a recoverable error.
    pub fn register(&mut self, name: impl Into<String>, factory: Factory) {
        let name = name.into();
        assert!(
            !self.factories.contains_key(&name),
            "plugin factory {name} is registered twice"
        );
        self.factories.insert(name, factory);
    }

    /// Registered factory names, sorted.
    pub fn names(&self) -> Vec<String> {
        self.factories.keys().cloned().collect()
    }

    /// Whether a factory is registered under this name.
    pub fn contains(&self, name: &str) -> bool {
        self.factories.contains_key(name)
    }

    fn get(&self, name: &str) -> Option<&Factory> {
        self.factories.get(name)
    }
}

/// One entry after every layer is folded together.
struct Merged {
    id: String,
    plugin: String,
    kind: PluginKind,
    config: Value,
    before: Vec<String>,
    after: Vec<String>,
    critical: bool,
}

/// Fold later layers into earlier ones: same id means patch.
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
                    });
                }
            }
        }
    }
    Ok(merged)
}

/// One instantiated plugin plus the order hints it declared.
struct Assembled {
    mounted: Mounted,
    before: Vec<&'static str>,
    after: Vec<&'static str>,
}

/// A fully assembled plugin set, ready to mount into a kernel.
pub struct Assembly {
    entries: Vec<Assembled>,
}

impl std::fmt::Debug for Assembly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Assembly")
            .field("ids", &self.ids())
            .finish()
    }
}

impl Assembly {
    /// Mount every assembled plugin, carrying its ordering hints, and hand the
    /// builder back for more mounts or for build.
    ///
    /// Hints become Builder::order_hint calls, so the builder's topological
    /// sort sees them together with requires.
    pub fn mount_into(self, builder: Builder) -> Builder {
        let mut builder = builder;
        for entry in self.entries {
            builder = builder.mount(entry.mounted);
            for target in entry.before {
                builder = builder.order_hint(target, "");
            }
            for target in entry.after {
                builder = builder.order_hint("", target);
            }
        }
        builder
    }

    /// Build the kernel from this assembly.
    pub fn build(self) -> Result<Kernel> {
        self.mount_into(Builder::default()).build()
    }

    /// Assembled plugin ids in composition order: the order ids first appeared
    /// across the layers, before dependency sorting. Patches keep their slot.
    pub fn ids(&self) -> Vec<&'static str> {
        self.entries
            .iter()
            .map(|entry| entry.mounted.plugin.id())
            .collect()
    }
}

/// Merge layers, instantiate factories, validate ids, and prepare ordering.
///
/// Layers are ordered from broadest to narrowest; a later layer wins.
///
/// # Errors
///
/// Returns KernelError::Bundle carrying a BundleError: malformed TOML, a
/// plugin factory change across layers, an invalid or mismatched id, a missing
/// factory on a critical row (a missing factory on a non-critical row only
/// warns and skips the plugin), a factory that rejected its config, or an
/// ordering hint that names a plugin absent from the assembly.
pub fn assemble(registry: &Registry, layers: &[Bundle]) -> Result<Assembly> {
    let merged = merge_layers(layers)?;
    let mut instantiated: Vec<(Mounted, Merged)> = Vec::with_capacity(merged.len());
    let mut static_ids: HashMap<String, &'static str> = HashMap::new();

    for entry in merged {
        if !valid_plugin_id(&entry.id) {
            return Err(BundleError::InvalidId {
                id: entry.id.clone(),
            }
            .into());
        }
        let Some(factory) = registry.get(&entry.plugin) else {
            if entry.critical {
                return Err(BundleError::MissingFactory {
                    id: entry.id,
                    plugin: entry.plugin,
                }
                .into());
            }
            tracing::warn!(
                plugin = entry.id.as_str(),
                factory = entry.plugin.as_str(),
                "skipping non-critical plugin: no factory registered"
            );
            continue;
        };
        let plugin = factory(&entry.config).map_err(|source| BundleError::Factory {
            id: entry.id.clone(),
            source: Box::new(source),
        })?;
        let actual = plugin.id();
        if actual != entry.id {
            return Err(BundleError::IdMismatch {
                declared: entry.id.clone(),
                actual: actual.to_string(),
            }
            .into());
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

    // Hints may only name plugins that are actually part of the assembly; a
    // target that was skipped or never declared is an error, not silence.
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
            before,
            after,
        });
    }

    Ok(Assembly { entries })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;
    use crate::ctx::Ctx;
    use crate::error::KernelError;

    struct Simple {
        id: &'static str,
        requires: &'static [&'static str],
    }

    impl Plugin for Simple {
        fn id(&self) -> &'static str {
            self.id
        }

        fn requires(&self) -> &'static [&'static str] {
            self.requires
        }

        fn apply(&self, _ctx: &Ctx, _config: &Value) -> Result<()> {
            Ok(())
        }
    }

    fn plugin(id: &'static str) -> Box<dyn Plugin> {
        Box::new(Simple { id, requires: &[] })
    }

    fn factory(id: &'static str) -> Factory {
        Arc::new(move |_config: &Value| Ok(plugin(id)))
    }

    fn requiring_factory(id: &'static str, requires: &'static [&'static str]) -> Factory {
        Arc::new(move |_config: &Value| Ok(Box::new(Simple { id, requires }) as Box<dyn Plugin>))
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
    fn non_critical_missing_factory_is_skipped() {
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

        let assembly = assemble(&registry, &layers).expect("only the missing plugin is skipped");
        assert_eq!(assembly.ids(), ["kept"]);
        assert_eq!(assembly.build().expect("kernel builds").applied(), ["kept"]);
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
            "[[plugins]]\nid = \"declared\"\nplugin = \"renamed\"\n",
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
        let layers = [parse("[[plugins]]\nid = \"Bad\"\nplugin = \"known\"\n")];

        match assemble(&registry, &layers).expect_err("invalid id must be rejected") {
            KernelError::Bundle(BundleError::InvalidId { id }) => assert_eq!(id, "Bad"),
            other => panic!("unexpected {other:?}"),
        }
    }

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
        let registry = registry(vec![
            ("needs-b", requiring_factory("a", &["b"])),
            ("b", factory("b")),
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
            "[[plugins]]\nid = \"picky-entry\"\nplugin = \"picky\"\n",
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
