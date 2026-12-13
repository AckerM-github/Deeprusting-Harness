//! Assembling plugins into a running kernel.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use crate::ctx::{Ctx, Scope, Services};
use crate::error::{KernelError, Result};
use crate::plugin::Mounted;
use crate::validate;

/// A kernel with every plugin applied.
pub struct Kernel {
    // Declared first so dropping a kernel runs its cleanups while the service
    // table they may use is still alive.
    scope: Scope,
    services: Arc<Services>,
    report: BuildReport,
    schemas: Vec<(&'static str, Option<Value>)>,
}

impl std::fmt::Debug for Kernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kernel")
            .field("applied", &self.applied())
            .finish_non_exhaustive()
    }
}

impl Kernel {
    /// Start building.
    pub fn builder() -> Builder {
        Builder::default()
    }

    /// The shared service table.
    pub fn services(&self) -> &Arc<Services> {
        &self.services
    }

    /// A fresh context handle, for late registrations.
    ///
    /// The handle shares the kernel's cleanup scope, so effects registered
    /// through it are disposed together with the plugins' own effects.
    pub fn ctx(&self, plugin_id: &'static str) -> Ctx {
        Ctx::with_scope(self.services.clone(), plugin_id, self.scope.clone())
    }

    /// Fetch a service.
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.services.get::<T>()
    }

    /// Ids in the order they were applied.
    pub fn applied(&self) -> &[&'static str] {
        &self.report.applied
    }

    /// Outcome of the build: applied, skipped, and failed plugins.
    ///
    /// This is the durable consumer of
    /// [`Plugin::optional_requires`](crate::Plugin::optional_requires) and
    /// [`Builder::fail_fast`]: a host can render exactly what ran, what was
    /// left out, and why, without re-deriving it from logs.
    pub fn build_report(&self) -> &BuildReport {
        &self.report
    }

    /// Configuration schemas of the applied plugins, in application order.
    ///
    /// This is the consumer of [`Plugin::schema`](crate::Plugin::schema): a
    /// host can render configuration forms for exactly the plugins that are
    /// running, in the order they run.
    pub fn plugin_schemas(&self) -> Vec<(&'static str, Option<Value>)> {
        self.schemas.clone()
    }

    /// Tear the kernel down, running every cleanup the plugins registered.
    ///
    /// Cleanups run in reverse registration order (the last registered cleanup
    /// runs first), and only after they all ran is the service table cleared,
    /// so a cleanup may still use services. Dropping the kernel runs the same
    /// cleanups; this method makes the teardown explicit and observable.
    ///
    /// Idempotent: a second call finds nothing left to do.
    pub fn dispose(&mut self) {
        let scope = std::mem::take(&mut self.scope);
        scope.dispose();
        self.services.clear();
    }
}

/// A plugin left out of the kernel because an optional requirement is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedPlugin {
    /// Id of the skipped plugin.
    pub id: &'static str,
    /// Optional requirement names no active plugin provides.
    pub missing: Vec<&'static str>,
}

/// A plugin whose `apply` failed while the build continued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginFailure {
    /// Id of the plugin that failed.
    pub id: &'static str,
    /// Display form of the error `apply` returned.
    pub error: String,
}

/// What one build did with the plugins it was given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildReport {
    /// Ids in the order they were applied.
    pub applied: Vec<&'static str>,
    /// Plugins skipped for missing optional requirements.
    pub skipped: Vec<SkippedPlugin>,
    /// Plugin failures tolerated by [`Builder::fail_fast`].
    pub failed: Vec<PluginFailure>,
}

/// An explicit ordering constraint attached to one mounted plugin.
#[derive(Clone, Copy)]
struct OrderHint {
    /// Plugin the hint belongs to (the most recently mounted one).
    plugin: &'static str,
    /// Id that must be applied after this plugin, if any.
    before: Option<&'static str>,
    /// Id that must be applied before this plugin, if any.
    after: Option<&'static str>,
}

/// Collects plugins, then resolves them in dependency order.
pub struct Builder {
    entries: Vec<Mounted>,
    hints: Vec<OrderHint>,
    validate_config: bool,
    fail_fast: bool,
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            hints: Vec::new(),
            validate_config: false,
            fail_fast: true,
        }
    }
}

impl Builder {
    /// Add one plugin.
    pub fn mount(mut self, mounted: Mounted) -> Self {
        self.entries.push(mounted);
        self
    }

    /// Add several plugins.
    pub fn mount_all(mut self, mounted: impl IntoIterator<Item = Mounted>) -> Self {
        self.entries.extend(mounted);
        self
    }

    /// Order the most recently mounted plugin against its neighbours.
    ///
    /// A non-empty `before` means the plugin mounted last must be applied
    /// before that id; a non-empty `after` means it must be applied after it.
    /// Pass an empty string for a side without a constraint. Hints join
    /// requires in the topological sort, so a hint that contradicts a
    /// requirement surfaces as a cycle.
    ///
    /// # Panics
    ///
    /// Panics when no plugin has been mounted yet. A hint belongs to the entry
    /// most recently passed to mount, so emitting one first is a host
    /// programming error, never input from a bundle file.
    pub fn order_hint(mut self, before: &'static str, after: &'static str) -> Self {
        let Some(entry) = self.entries.last() else {
            panic!("Builder::order_hint called before any plugin was mounted");
        };
        self.hints.push(OrderHint {
            plugin: entry.plugin.id(),
            before: (!before.is_empty()).then_some(before),
            after: (!after.is_empty()).then_some(after),
        });
        self
    }

    /// Validate every mounted config against its plugin's `schema` before
    /// applying anything.
    ///
    /// Defaults to off so existing builds keep their behavior. When on, the
    /// first invalid configuration aborts the build with
    /// [`KernelError::Config`], naming the plugin and a JSON Pointer such as
    /// `/plugins/0/config/approval`.
    ///
    /// Only the subset described in the `validate` module is enforced; schema
    /// keywords outside it are ignored.
    pub fn validate_config(mut self, validate: bool) -> Self {
        self.validate_config = validate;
        self
    }

    /// Choose whether the first `apply` failure aborts the build.
    ///
    /// Defaults to on. With it off, a failing plugin is recorded in the
    /// [`BuildReport`] and the remaining plugins still apply; [`Builder::build`]
    /// then only fails when no plugin applied at all.
    pub fn fail_fast(mut self, fail_fast: bool) -> Self {
        self.fail_fast = fail_fast;
        self
    }

    /// Build the kernel.
    ///
    /// With the default `fail_fast(true)`, the first `apply` failure aborts the
    /// build. With `fail_fast(false)`, failures are recorded in the report and
    /// the build only fails when no plugin applied at all.
    ///
    /// Plugins whose optional requirements are missing are skipped, never
    /// failed; [`Kernel::build_report`] on the returned kernel lists them.
    pub fn build(self) -> Result<Kernel> {
        self.assemble().0
    }

    /// Build the kernel and return its report even when the build fails.
    ///
    /// This is the error-preserving form of [`Builder::build`]: a host that
    /// wants to show why a plugin was skipped or failed can inspect the report
    /// next to the error. The kernel is the same value `build` would return.
    pub fn build_report(self) -> (Result<Kernel>, BuildReport) {
        self.assemble()
    }

    fn assemble(self) -> (Result<Kernel>, BuildReport) {
        let Builder {
            entries,
            hints,
            validate_config,
            fail_fast,
        } = self;
        let mut report = BuildReport::default();

        let mut mounted: HashMap<&'static str, usize> = HashMap::new();
        for (index, entry) in entries.iter().enumerate() {
            let id = entry.plugin.id();
            if mounted.insert(id, index).is_some() {
                return (Err(KernelError::Duplicate(id.to_string())), report);
            }
        }

        if validate_config {
            for (index, entry) in entries.iter().enumerate() {
                let Some(schema) = entry.plugin.schema() else {
                    continue;
                };
                let Some(error) = validate::validate(&schema, &entry.config) else {
                    continue;
                };
                let pointer = format!("/plugins/{index}/config{}", error.pointer);
                return (
                    Err(KernelError::Config {
                        plugin: entry.plugin.id().to_string(),
                        pointer,
                        message: error.message,
                    }),
                    report,
                );
            }
        }

        // Optional requirements are matched by service name: a name is met
        // when another active plugin declares it in `provides`, or when it is
        // the id of an active plugin. A plugin whose optional requirements are
        // unmet is skipped and stops providing its own services, so iterate
        // until the active set stops shrinking.
        let mut active = vec![true; entries.len()];
        loop {
            let provided: HashSet<&'static str> = entries
                .iter()
                .enumerate()
                .filter(|(index, _)| active[*index])
                .flat_map(|(_, entry)| entry.plugin.provides().iter().copied())
                .collect();
            let active_ids: HashSet<&'static str> = entries
                .iter()
                .enumerate()
                .filter(|(index, _)| active[*index])
                .map(|(_, entry)| entry.plugin.id())
                .collect();
            let mut changed = false;
            for (index, entry) in entries.iter().enumerate() {
                if !active[index] {
                    continue;
                }
                let missing: Vec<&'static str> = entry
                    .plugin
                    .optional_requires()
                    .iter()
                    .copied()
                    .filter(|name| !provided.contains(name) && !active_ids.contains(name))
                    .collect();
                if !missing.is_empty() {
                    active[index] = false;
                    report.skipped.push(SkippedPlugin {
                        id: entry.plugin.id(),
                        missing,
                    });
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        // An ordering hint at a skipped plugin is dropped instead of failing:
        // the plugin was mounted, its optional requirements simply were not
        // met. A hint at a target that was never mounted still fails below.
        let active_ids: HashSet<&'static str> = entries
            .iter()
            .enumerate()
            .filter(|(index, _)| active[*index])
            .map(|(_, entry)| entry.plugin.id())
            .collect();
        let known_target =
            |target: &'static str| active_ids.contains(target) || !mounted.contains_key(target);
        let hints: Vec<OrderHint> = hints
            .into_iter()
            .filter(|hint| active_ids.contains(hint.plugin))
            .filter(|hint| hint.before.is_none_or(known_target))
            .filter(|hint| hint.after.is_none_or(known_target))
            .collect();

        let entries: Vec<Mounted> = entries
            .into_iter()
            .zip(active)
            .filter_map(|(entry, active)| active.then_some(entry))
            .collect();
        let mut by_id: HashMap<&'static str, usize> = HashMap::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            by_id.insert(entry.plugin.id(), index);
        }
        for entry in &entries {
            for requirement in entry.plugin.requires() {
                if !by_id.contains_key(requirement) {
                    return (
                        Err(KernelError::UnknownRequirement {
                            plugin: entry.plugin.id().to_string(),
                            missing: (*requirement).to_string(),
                        }),
                        report,
                    );
                }
            }
        }

        let order = match resolve_order(&entries, &by_id, &hints) {
            Ok(order) => order,
            Err(error) => return (Err(error), report),
        };
        let services = Arc::new(Services::new());
        // One scope for the whole build: every plugin handle shares it, so
        // the cleanups are registered in global order and disposal can run
        // them in reverse. It is declared right after `services` so a failed
        // build drops the scope (rolling its cleanups back) before the
        // service table those cleanups may touch is dropped.
        let scope = Scope::new();
        let mut applied = Vec::with_capacity(order.len());
        let mut schemas = Vec::with_capacity(order.len());

        for index in order {
            let entry = &entries[index];
            let id = entry.plugin.id();
            let schema = entry.plugin.schema();
            let ctx = Ctx::with_scope(services.clone(), id, scope.clone());
            tracing::debug!(plugin = id, "applying plugin");
            match entry.plugin.apply(&ctx, &entry.config) {
                Ok(()) => {
                    applied.push(id);
                    schemas.push((id, schema));
                }
                Err(source) => {
                    if fail_fast {
                        report.applied = applied;
                        return (
                            Err(KernelError::Apply {
                                id: id.to_string(),
                                source: Box::new(ApplyFailure(source.to_string())),
                            }),
                            report,
                        );
                    }
                    tracing::warn!(plugin = id, error = %source, "plugin failed; continuing");
                    report.failed.push(PluginFailure {
                        id,
                        error: source.to_string(),
                    });
                }
            }
        }

        if !fail_fast && applied.is_empty() && !entries.is_empty() {
            return (
                Err(KernelError::NothingApplied {
                    failed: report.failed.len(),
                    skipped: report.skipped.len(),
                }),
                report,
            );
        }

        report.applied = applied;
        let kernel = Kernel {
            scope,
            services,
            report: report.clone(),
            schemas,
        };
        (Ok(kernel), report)
    }
}

#[derive(Debug)]
struct ApplyFailure(String);

impl std::fmt::Display for ApplyFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ApplyFailure {}

fn resolve_order(
    entries: &[Mounted],
    by_id: &HashMap<&'static str, usize>,
    hints: &[OrderHint],
) -> Result<Vec<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Fresh,
        Visiting,
        Done,
    }

    // Every node's dependency set is its requires plus the ordering hints that
    // translate to "must come before me": a hint's `after` target is a direct
    // dependency, and a hint's `before` target gains the hinting plugin as a
    // dependency. A hint that points at nothing is an error, never ignored.
    let mut dependencies: Vec<Vec<usize>> = vec![Vec::new(); entries.len()];
    for (index, entry) in entries.iter().enumerate() {
        for requirement in entry.plugin.requires() {
            let dependency =
                by_id
                    .get(*requirement)
                    .ok_or_else(|| KernelError::UnknownRequirement {
                        plugin: entry.plugin.id().to_string(),
                        missing: (*requirement).to_string(),
                    })?;
            dependencies[index].push(*dependency);
        }
    }

    // A satisfied optional requirement orders the provider before the plugin
    // that needs it, just like a hard requirement does. Missing optional
    // requirements were already handled by skipping, so they never reach this
    // sort.
    let mut providers: HashMap<&'static str, usize> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        for name in entry.plugin.provides() {
            providers.entry(*name).or_insert(index);
        }
    }
    for (index, entry) in entries.iter().enumerate() {
        for requirement in entry.plugin.optional_requires() {
            let provider = providers
                .get(*requirement)
                .or_else(|| by_id.get(*requirement));
            if let Some(&dependency) = provider {
                if dependency != index {
                    dependencies[index].push(dependency);
                }
            }
        }
    }
    for hint in hints {
        let Some(&plugin) = by_id.get(hint.plugin) else {
            continue;
        };
        if let Some(target) = hint.before {
            let target = by_id
                .get(target)
                .ok_or_else(|| KernelError::UnknownOrderTarget {
                    plugin: hint.plugin.to_string(),
                    target: target.to_string(),
                })?;
            dependencies[*target].push(plugin);
        }
        if let Some(target) = hint.after {
            let target = by_id
                .get(target)
                .ok_or_else(|| KernelError::UnknownOrderTarget {
                    plugin: hint.plugin.to_string(),
                    target: target.to_string(),
                })?;
            dependencies[plugin].push(*target);
        }
    }

    let mut marks = vec![Mark::Fresh; entries.len()];
    let mut order = Vec::with_capacity(entries.len());

    // Iterative post-order DFS keeps the stack off the heap for reasonable
    // plugin counts and gives a deterministic order (declaration order).
    for root in 0..entries.len() {
        if marks[root] == Mark::Done {
            continue;
        }
        let mut stack: Vec<(usize, bool)> = vec![(root, false)];
        while let Some((index, expanded)) = stack.pop() {
            if expanded {
                if marks[index] != Mark::Done {
                    marks[index] = Mark::Done;
                    order.push(index);
                }
                continue;
            }
            match marks[index] {
                Mark::Done => continue,
                Mark::Visiting => {
                    return Err(KernelError::Cycle(entries[index].plugin.id().to_string()));
                }
                Mark::Fresh => {}
            }
            marks[index] = Mark::Visiting;
            stack.push((index, true));
            for dependency in dependencies[index].iter().rev() {
                match marks[*dependency] {
                    Mark::Visiting => {
                        return Err(KernelError::Cycle(
                            entries[*dependency].plugin.id().to_string(),
                        ));
                    }
                    Mark::Done => {}
                    Mark::Fresh => stack.push((*dependency, false)),
                }
            }
        }
    }

    Ok(order)
}

/// Apply a plugin set with no ordering surprises, for tests and small tools.
pub fn build(entries: Vec<Mounted>) -> Result<Kernel> {
    Builder::default().mount_all(entries).build()
}

/// Reject an id that could not round-trip through configuration keys.
pub fn valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::Plugin;
    use parking_lot::Mutex;
    use serde_json::{json, Value};

    #[derive(Default)]
    struct Recorder(Mutex<Vec<&'static str>>);

    struct Mark {
        id: &'static str,
        needs: &'static [&'static str],
        fails: bool,
    }

    impl Plugin for Mark {
        fn id(&self) -> &'static str {
            self.id
        }
        fn requires(&self) -> &'static [&'static str] {
            self.needs
        }
        fn schema(&self) -> Option<Value> {
            Some(json!({"type": "object"}))
        }
        fn apply(&self, ctx: &Ctx, config: &Value) -> Result<()> {
            if self.fails {
                return Err(crate::error::KernelError::MissingService {
                    service: "simulated",
                });
            }
            let recorder = ctx.require::<Recorder>()?;
            recorder.0.lock().push(self.id);
            assert_eq!(*config, json!({"id": self.id}), "config reaches plugin");
            Ok(())
        }
    }

    fn mark(id: &'static str, needs: &'static [&'static str], fails: bool) -> Mounted {
        Mounted::with_config(Mark { id, needs, fails }, json!({"id": id}))
    }

    fn recorder_plugin() -> Mounted {
        struct Provide;
        impl Plugin for Provide {
            fn id(&self) -> &'static str {
                "recorder"
            }
            fn apply(&self, ctx: &Ctx, _config: &Value) -> Result<()> {
                ctx.provide(Recorder::default());
                Ok(())
            }
        }
        Mounted::bare(Provide)
    }

    #[test]
    fn dependencies_apply_before_dependents() {
        let kernel = Builder::default()
            .mount(recorder_plugin())
            .mount(mark("c", &["b"], false))
            .mount(mark("b", &["a"], false))
            .mount(mark("a", &[], false))
            .build()
            .expect("kernel builds");

        assert_eq!(kernel.applied(), &["recorder", "a", "b", "c"]);
        let recorder = kernel.get::<Recorder>().expect("recorder");
        assert_eq!(*recorder.0.lock(), vec!["a", "b", "c"]);
    }

    #[test]
    fn unknown_requirement_is_rejected() {
        let error = Builder::default()
            .mount(mark("a", &["nope"], false))
            .build()
            .expect_err("must fail");
        assert!(matches!(
            error,
            KernelError::UnknownRequirement { ref missing, .. } if missing == "nope"
        ));
    }

    #[test]
    fn cycles_are_rejected() {
        let error = Builder::default()
            .mount(mark("a", &["b"], false))
            .mount(mark("b", &["a"], false))
            .build()
            .expect_err("must fail");
        assert!(matches!(error, KernelError::Cycle(_)));
    }

    #[test]
    fn duplicate_ids_are_rejected() {
        let error = Builder::default()
            .mount(mark("a", &[], false))
            .mount(mark("a", &[], false))
            .build()
            .expect_err("must fail");
        assert!(matches!(error, KernelError::Duplicate(_)));
    }

    #[test]
    fn failing_plugin_reports_its_id() {
        let error = Builder::default()
            .mount(recorder_plugin())
            .mount(mark("bad", &[], true))
            .build()
            .expect_err("must fail");
        match error {
            KernelError::Apply { id, .. } => assert_eq!(id, "bad"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn plugin_ids_are_validated() {
        assert!(valid_plugin_id("drust-llm-openai"));
        assert!(!valid_plugin_id(""));
        assert!(!valid_plugin_id("Bad"));
        assert!(!valid_plugin_id("-leading"));
    }

    /// A plugin that registers three cleanups, each appending `base + index`
    /// to a shared vector.
    struct Cleaner {
        id: &'static str,
        order: Arc<Mutex<Vec<u32>>>,
        base: u32,
        schema: Option<Value>,
    }

    impl Plugin for Cleaner {
        fn id(&self) -> &'static str {
            self.id
        }
        fn schema(&self) -> Option<Value> {
            self.schema.clone()
        }
        fn apply(&self, ctx: &Ctx, _config: &Value) -> Result<()> {
            for index in 1..=3 {
                let order = self.order.clone();
                let value = self.base + index;
                ctx.effect(move || order.lock().push(value));
            }
            Ok(())
        }
    }

    fn cleaner(id: &'static str, order: &Arc<Mutex<Vec<u32>>>, base: u32) -> Mounted {
        Mounted::bare(Cleaner {
            id,
            order: order.clone(),
            base,
            schema: None,
        })
    }

    #[test]
    fn cleanups_run_in_reverse_registration_order() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .mount(cleaner("cleaner", &order, 0))
            .build()
            .expect("kernel builds");
        kernel.dispose();
        assert_eq!(*order.lock(), vec![3, 2, 1]);
    }

    #[test]
    fn dispose_is_idempotent() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .mount(cleaner("cleaner", &order, 0))
            .build()
            .expect("kernel builds");
        kernel.dispose();
        kernel.dispose();
        assert_eq!(*order.lock(), vec![3, 2, 1]);
    }

    #[test]
    fn cleanups_from_later_plugins_run_first() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .mount(cleaner("first", &order, 0))
            .mount(cleaner("second", &order, 3))
            .build()
            .expect("kernel builds");
        kernel.dispose();
        assert_eq!(*order.lock(), vec![6, 5, 4, 3, 2, 1]);
    }

    #[test]
    fn dropping_the_kernel_runs_cleanups() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let kernel = Builder::default()
            .mount(cleaner("cleaner", &order, 0))
            .build()
            .expect("kernel builds");
        drop(kernel);
        assert_eq!(*order.lock(), vec![3, 2, 1]);
    }

    #[test]
    fn scope_disposes_exactly_once() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let scope = Scope::new();
        for index in 1..=3 {
            let order = order.clone();
            scope.effect(move || order.lock().push(index));
        }
        assert_eq!(scope.len(), 3);
        scope.clone().dispose();
        assert!(scope.is_disposed());
        drop(scope);
        assert_eq!(*order.lock(), vec![3, 2, 1]);
    }

    #[test]
    fn dispose_without_effects_leaves_plugin_metadata_alone() {
        let mut kernel = Builder::default()
            .mount(recorder_plugin())
            .build()
            .expect("kernel builds");
        assert_eq!(kernel.applied(), &["recorder"]);
        let schemas = kernel.plugin_schemas();
        kernel.dispose();
        assert_eq!(kernel.applied(), &["recorder"]);
        assert_eq!(kernel.plugin_schemas(), schemas);
        assert!(kernel.get::<Recorder>().is_none());
    }

    #[test]
    fn dispose_clears_the_service_table() {
        let mut kernel = Builder::default()
            .mount(recorder_plugin())
            .build()
            .expect("kernel builds");
        assert!(kernel.get::<Recorder>().is_some());
        kernel.dispose();
        assert!(kernel.get::<Recorder>().is_none());
        assert!(kernel.services().get::<Recorder>().is_none());
    }

    #[test]
    fn plugin_schemas_follow_execution_order() {
        let kernel = Builder::default()
            .mount(recorder_plugin())
            .mount(mark("a", &[], false))
            .build()
            .expect("kernel builds");
        let schemas = kernel.plugin_schemas();
        assert_eq!(schemas.len(), 2);
        assert_eq!(schemas[0].0, "recorder");
        assert!(schemas[0].1.is_none());
        assert_eq!(schemas[1].0, "a");
        assert_eq!(schemas[1].1, Some(json!({"type": "object"})));
    }

    #[test]
    fn effects_registered_from_a_late_context_are_disposed() {
        let mut kernel = Builder::default()
            .mount(recorder_plugin())
            .build()
            .expect("kernel builds");
        let order = Arc::new(Mutex::new(Vec::new()));
        let ctx = kernel.ctx("late");
        let sink = order.clone();
        ctx.effect(move || sink.lock().push(9));
        kernel.dispose();
        assert_eq!(*order.lock(), vec![9]);
    }
}
