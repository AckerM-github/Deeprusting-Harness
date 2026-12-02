//! The shared tool host service.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use drust_kernel::{Ctx, Plugin, Result as KernelResult};
use drust_tools::Registry;
use serde_json::Value;

use crate::PresetError;

/// Id of the internal plugin that provides [`ToolHost`].
pub(crate) const HOST_PLUGIN_ID: &str = "preset-host";

/// A kernel service holding the tool registry tool plugins register into.
///
/// The kernel hands services out by type, so a tool plugin fetches this with
/// `ctx.require::<ToolHost>()` and locks it before registering its tools.
/// Cloning a host shares the same registry.
#[derive(Clone, Debug)]
pub struct ToolHost(Arc<Mutex<Registry>>);

impl ToolHost {
    /// Wrap a registry in a fresh host.
    pub fn new(registry: Registry) -> Self {
        Self(Arc::new(Mutex::new(registry)))
    }

    /// Lock the shared registry.
    ///
    /// A poisoned lock is recovered instead of panicking: a panic while
    /// registering one plugin must not make every other tool unreachable.
    /// Tools registered before the panic remain in the registry.
    pub fn registry(&self) -> MutexGuard<'_, Registry> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take the registry out of this host.
    ///
    /// When other hosts still share the registry the value is cloned, so the
    /// call succeeds either way; the caller always owns the returned registry.
    ///
    /// # Errors
    ///
    /// Returns [`PresetError::Poisoned`] when the mutex was poisoned by a
    /// panic that happened while it was locked.
    pub fn into_registry(self) -> Result<Registry, PresetError> {
        match Arc::try_unwrap(self.0) {
            Ok(mutex) => mutex.into_inner().map_err(|_| PresetError::Poisoned),
            Err(shared) => Ok(shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()),
        }
    }
}

/// Internal plugin that installs an empty [`ToolHost`] service.
///
/// It is mounted before every preset row so the tool plugins can require the
/// service from the very first [`Plugin::apply`] call. It contributes no tools
/// of its own and is hidden from [`crate::Preset::ids`].
pub(crate) struct HostPlugin;

impl Plugin for HostPlugin {
    fn id(&self) -> &'static str {
        HOST_PLUGIN_ID
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> KernelResult<()> {
        ctx.provide(ToolHost::new(Registry::new()));
        Ok(())
    }
}
