//! The context a plugin sees.
//!
//! Service lookup is typed: `ctx.get::<dyn ToolRegistry>()` style use is meant
//! to go through `Arc<T>` services, so a plugin can never pull a service it did
//! not declare interest in by string.
//!
//! A second, string-keyed table carries arbitrary JSON values. It exists so
//! third-party plugins can share `serde_json::Value` services without
//! exporting a Rust type through a shared crate; see [`Ctx::provide_raw`] and
//! [`Ctx::get_raw`].
//!
//! Every context also owns a [`Scope`]. Cleanup callbacks registered through
//! [`Ctx::effect`] run in reverse registration order when the scope is
//! disposed, which is what makes plugin unmount and hot reload possible: a
//! plugin registers an undo action for everything it adds, and the kernel runs
//! those undos when it is torn down.

use std::any::{type_name, Any, TypeId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde_json::Value;

use crate::error::{KernelError, Result};

type Service = Arc<dyn Any + Send + Sync>;

/// One cleanup callback registered on a [`Scope`].
type Effect = Box<dyn FnOnce() + Send + 'static>;

/// Shared service table behind every context handle.
///
/// Two tables share one lifetime: typed services keyed by [`TypeId`]
/// (written by [`Ctx::provide`]) and named raw JSON values keyed by string
/// (written by [`Ctx::provide_raw`]). The namespaces are separate, so a raw
/// name can never shadow a typed service and both kinds coexist.
#[derive(Default)]
pub struct Services {
    map: RwLock<HashMap<TypeId, Service>>,
    raw: RwLock<HashMap<String, Value>>,
}

impl Services {
    /// Create an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Store a service, replacing any previous value of the same type.
    pub fn provide<T: Send + Sync + 'static>(&self, value: T) {
        self.map.write().insert(TypeId::of::<T>(), Arc::new(value));
    }

    /// Store an already shared service.
    pub fn provide_arc<T: Send + Sync + 'static>(&self, value: Arc<T>) {
        self.map.write().insert(TypeId::of::<T>(), value);
    }

    /// Fetch a service by type.
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let stored = self.map.read().get(&TypeId::of::<T>())?.clone();
        stored.downcast::<T>().ok()
    }

    /// Store a named raw value.
    ///
    /// A later call with the same name replaces the previous value (the last
    /// writer wins). The table is untyped, so the kernel cannot check that two
    /// plugins agree on the shape behind a name.
    pub fn provide_raw(&self, name: &str, value: Value) {
        self.raw.write().insert(name.to_string(), value);
    }

    /// Fetch a named raw value, or `None`.
    pub fn get_raw(&self, name: &str) -> Option<Value> {
        self.raw.read().get(name).cloned()
    }

    /// Names of the raw services currently registered, sorted.
    pub fn raw_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.raw.read().keys().cloned().collect();
        names.sort();
        names
    }

    /// Remove every registered service.
    ///
    /// Disposing a kernel calls this after the plugin cleanups have run, which
    /// is how a service provided with [`Ctx::provide`] is revoked. Values are
    /// moved out of the lock before they are dropped so a service destructor
    /// can never deadlock against this table.
    pub fn clear(&self) {
        let typed = std::mem::take(&mut *self.map.write());
        let raw = std::mem::take(&mut *self.raw.write());
        drop(typed);
        drop(raw);
    }
}

struct ScopeState {
    effects: Mutex<Vec<Effect>>,
    disposed: AtomicBool,
}

impl ScopeState {
    fn new() -> Self {
        Self {
            effects: Mutex::new(Vec::new()),
            disposed: AtomicBool::new(false),
        }
    }

    fn run(&self) {
        if self.disposed.swap(true, Ordering::SeqCst) {
            return;
        }
        let effects = std::mem::take(&mut *self.effects.lock());
        for effect in effects.into_iter().rev() {
            effect();
        }
    }
}

impl Drop for ScopeState {
    fn drop(&mut self) {
        self.run();
    }
}

/// A collection of cleanup callbacks that run in reverse registration order.
///
/// A scope is cheap to clone and every clone shares the same callbacks and the
/// same disposed flag, so [`Scope::dispose`] on any clone runs the callbacks
/// exactly once. The callbacks also run when the last clone is dropped, so a
/// scope behaves as a mount guard even when disposal is forgotten.
#[derive(Clone)]
pub struct Scope {
    state: Arc<ScopeState>,
}

impl Default for Scope {
    fn default() -> Self {
        Self::new()
    }
}

impl Scope {
    /// Create an empty, undisposed scope.
    pub fn new() -> Self {
        Self {
            state: Arc::new(ScopeState::new()),
        }
    }

    /// Register a cleanup callback.
    ///
    /// Callbacks run in reverse registration order: the one registered last
    /// runs first. Registering on an already disposed scope runs the callback
    /// immediately, so a late registration is never leaked.
    pub fn effect(&self, cleanup: impl FnOnce() + Send + 'static) {
        if self.state.disposed.load(Ordering::SeqCst) {
            cleanup();
            return;
        }
        let mut effects = self.state.effects.lock();
        // Disposal swaps the flag before it takes the lock, so re-checking
        // while holding the lock orders a concurrent registration after the
        // cleanups instead of losing it.
        if self.state.disposed.load(Ordering::SeqCst) {
            drop(effects);
            cleanup();
            return;
        }
        effects.push(Box::new(cleanup));
    }

    /// Number of callbacks still waiting to run.
    pub fn len(&self) -> usize {
        self.state.effects.lock().len()
    }

    /// Whether no callback is waiting to run.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether the callbacks already ran (or started running).
    pub fn is_disposed(&self) -> bool {
        self.state.disposed.load(Ordering::SeqCst)
    }

    /// Run every registered callback in reverse registration order.
    ///
    /// Idempotent: later calls, and the last [`Drop`], do nothing. The
    /// callbacks of a shared scope run exactly once, no matter which clone
    /// disposes it first.
    pub fn dispose(self) {
        self.state.run();
    }
}

/// A handle a plugin uses to register its contributions.
#[derive(Clone)]
pub struct Ctx {
    services: Arc<Services>,
    plugin_id: &'static str,
    scope: Scope,
}

impl Ctx {
    /// Build a handle for one plugin, owning a fresh cleanup scope.
    pub fn new(services: Arc<Services>, plugin_id: &'static str) -> Self {
        Self {
            services,
            plugin_id,
            scope: Scope::new(),
        }
    }

    /// Build a handle that registers its cleanups on an existing scope.
    pub(crate) fn with_scope(
        services: Arc<Services>,
        plugin_id: &'static str,
        scope: Scope,
    ) -> Self {
        Self {
            services,
            plugin_id,
            scope,
        }
    }

    /// Id of the plugin holding this handle.
    pub fn plugin_id(&self) -> &'static str {
        self.plugin_id
    }

    /// Register a cleanup callback for everything this plugin added.
    ///
    /// The kernel runs the callbacks in reverse registration order when it is
    /// disposed, so a plugin can undo its contributions on unmount or hot
    /// reload. Registering after disposal runs the callback immediately.
    pub fn effect(&self, cleanup: impl FnOnce() + Send + 'static) {
        self.scope.effect(cleanup);
    }

    /// The cleanup scope shared by this handle and the kernel that built it.
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// Register a service other plugins can request.
    pub fn provide<T: Send + Sync + 'static>(&self, value: T) {
        self.services.provide(value);
    }

    /// Register a service that callers share.
    pub fn provide_arc<T: Send + Sync + 'static>(&self, value: Arc<T>) {
        self.services.provide_arc(value);
    }

    /// Look up a service, or `None`.
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.services.get::<T>()
    }

    /// Look up a service a plugin cannot work without.
    pub fn require<T: Send + Sync + 'static>(&self) -> Result<Arc<T>> {
        self.get::<T>().ok_or(KernelError::MissingService {
            service: type_name::<T>(),
        })
    }

    /// Whether a service is registered.
    pub fn has<T: Send + Sync + 'static>(&self) -> bool {
        self.services.get::<T>().is_some()
    }

    /// Register a named raw service.
    ///
    /// Raw services let plugins share arbitrary JSON values under a string key
    /// without exporting a Rust type. They live in a separate table from the
    /// typed services written by [`Ctx::provide`], so the two never collide.
    pub fn provide_raw(&self, name: &str, value: Value) {
        self.services.provide_raw(name, value);
    }

    /// Fetch a named raw service, or `None`.
    ///
    /// The value is cloned out of the table so a caller cannot mutate the
    /// shared entry in place; re-provide it through [`Ctx::provide_raw`] to
    /// publish a new value. Raw values are expected to be small configuration
    /// or state snapshots, which is why cloning is acceptable.
    pub fn get_raw(&self, name: &str) -> Option<Value> {
        self.services.get_raw(name)
    }
}
