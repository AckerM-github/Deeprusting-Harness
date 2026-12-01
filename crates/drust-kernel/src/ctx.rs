//! The context a plugin sees.
//!
//! Service lookup is typed: `ctx.get::<dyn ToolRegistry>()` style use is meant
//! to go through `Arc<T>` services, so a plugin can never pull a service it did
//! not declare interest in by string.

use std::any::{type_name, Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;

use crate::error::{KernelError, Result};

type Service = Arc<dyn Any + Send + Sync>;

/// Shared service table behind every context handle.
#[derive(Default)]
pub struct Services {
    map: RwLock<HashMap<TypeId, Service>>,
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
}

/// A handle a plugin uses to register its contributions.
#[derive(Clone)]
pub struct Ctx {
    services: Arc<Services>,
    plugin_id: &'static str,
}

impl Ctx {
    /// Build a handle for one plugin.
    pub fn new(services: Arc<Services>, plugin_id: &'static str) -> Self {
        Self {
            services,
            plugin_id,
        }
    }

    /// Id of the plugin holding this handle.
    pub fn plugin_id(&self) -> &'static str {
        self.plugin_id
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
}
