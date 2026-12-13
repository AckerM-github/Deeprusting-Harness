//! What a plugin is.
//!
//! A plugin has five pieces, mirroring DSH: an id, a hard dependency list, an
//! optional dependency list, a config schema (kept as a JSON Schema for now),
//! and an `apply` that registers services, tools, or hooks through the context.

use serde_json::Value;

use crate::ctx::Ctx;
use crate::error::Result;

/// One unit of capability.
pub trait Plugin: Send + Sync {
    /// Stable id, used in configuration and diagnostics.
    fn id(&self) -> &'static str;

    /// Ids that must be applied before this one.
    ///
    /// A missing hard requirement aborts the build; use
    /// [`Plugin::optional_requires`] for a dependency the plugin can work
    /// without.
    fn requires(&self) -> &'static [&'static str] {
        &[]
    }

    /// Service names this plugin can use if something provides them.
    ///
    /// A name is met when another active plugin lists it in
    /// [`Plugin::provides`], or when it is the id of an active plugin. When a
    /// name is not met, the kernel skips this plugin and records the missing
    /// names in the [`BuildReport`](crate::BuildReport) instead of failing the
    /// build.
    ///
    /// A satisfied optional requirement also orders the provider before this
    /// plugin, exactly like a hard requirement.
    fn optional_requires(&self) -> &'static [&'static str] {
        &[]
    }

    /// Service names this plugin registers once it is applied.
    ///
    /// The kernel matches other plugins' optional requirements against these
    /// names, and hosts can use them for diagnostics and settings pages. The
    /// names are declarative: they do not have to be registered through
    /// [`Ctx::provide_raw`](crate::Ctx::provide_raw), though that is the usual
    /// way to share a raw service.
    fn provides(&self) -> &'static [&'static str] {
        &[]
    }

    /// JSON Schema for this plugin's configuration section.
    fn schema(&self) -> Option<Value> {
        None
    }

    /// Register everything this plugin contributes.
    fn apply(&self, ctx: &Ctx, config: &Value) -> Result<()>;
}

/// A plugin plus its configuration, as mounted in a kernel.
pub struct Mounted {
    /// The plugin.
    pub plugin: Box<dyn Plugin>,
    /// Configuration section for it.
    pub config: Value,
}

impl Mounted {
    /// Mount a plugin with no configuration.
    pub fn bare(plugin: impl Plugin + 'static) -> Self {
        Self {
            plugin: Box::new(plugin),
            config: Value::Object(Default::default()),
        }
    }

    /// Mount a plugin with a configuration section.
    pub fn with_config(plugin: impl Plugin + 'static, config: Value) -> Self {
        Self {
            plugin: Box::new(plugin),
            config,
        }
    }
}
