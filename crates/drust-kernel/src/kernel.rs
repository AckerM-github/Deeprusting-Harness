//! Assembling plugins into a running kernel.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ctx::{Ctx, Services};
use crate::error::{KernelError, Result};
use crate::plugin::Mounted;

/// A kernel with every plugin applied.
pub struct Kernel {
    services: Arc<Services>,
    applied: Vec<&'static str>,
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
    pub fn ctx(&self, plugin_id: &'static str) -> Ctx {
        Ctx::new(self.services.clone(), plugin_id)
    }

    /// Fetch a service.
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.services.get::<T>()
    }

    /// Ids in the order they were applied.
    pub fn applied(&self) -> &[&'static str] {
        &self.applied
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
        let mut applied = Vec::with_capacity(order.len());

        for index in order {
            let entry = &self.entries[index];
            let id = entry.plugin.id();
            let ctx = Ctx::new(services.clone(), id);
            tracing::debug!(plugin = id, "applying plugin");
            entry
                .plugin
                .apply(&ctx, &entry.config)
                .map_err(|source| KernelError::Apply {
                    id: id.to_string(),
                    source: Box::new(ApplyFailure(source.to_string())),
                })?;
            applied.push(id);
        }

        Ok(Kernel { services, applied })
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
}
