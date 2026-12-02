//! Assembling plugins into a running kernel.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use crate::ctx::{Ctx, Scope, Services};
use crate::error::{KernelError, Result};
use crate::plugin::Mounted;

/// A kernel with every plugin applied.
pub struct Kernel {
    // Declared first so dropping a kernel runs its cleanups while the service
    // table they may use is still alive.
    scope: Scope,
    services: Arc<Services>,
    applied: Vec<&'static str>,
    schemas: Vec<(&'static str, Option<Value>)>,
}

impl std::fmt::Debug for Kernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kernel")
            .field("applied", &self.applied)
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
        &self.applied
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
#[derive(Default)]
pub struct Builder {
    entries: Vec<Mounted>,
    hints: Vec<OrderHint>,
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

    /// Validate, order, and apply everything.
    pub fn build(self) -> Result<Kernel> {
        let mut by_id: HashMap<&'static str, usize> = HashMap::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let id = entry.plugin.id();
            if by_id.insert(id, index).is_some() {
                return Err(KernelError::Duplicate(id.to_string()));
            }
        }

        // Every requirement must be mounted.
        for entry in &self.entries {
            for requirement in entry.plugin.requires() {
                if !by_id.contains_key(requirement) {
                    return Err(KernelError::UnknownRequirement {
                        plugin: entry.plugin.id().to_string(),
                        missing: (*requirement).to_string(),
                    });
                }
            }
        }

        let order = resolve_order(&self.entries, &by_id, &self.hints)?;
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
            let entry = &self.entries[index];
            let id = entry.plugin.id();
            let schema = entry.plugin.schema();
            let ctx = Ctx::with_scope(services.clone(), id, scope.clone());
            tracing::debug!(plugin = id, "applying plugin");
            entry
                .plugin
                .apply(&ctx, &entry.config)
                .map_err(|source| KernelError::Apply {
                    id: id.to_string(),
                    source: Box::new(ApplyFailure(source.to_string())),
                })?;
            applied.push(id);
            schemas.push((id, schema));
        }

        Ok(Kernel {
            scope,
            services,
            applied,
            schemas,
        })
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

#[allow(dead_code)]
fn unused(_: HashSet<&'static str>) {}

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
