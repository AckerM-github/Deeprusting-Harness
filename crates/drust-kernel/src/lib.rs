//! The plugin kernel: a typed service table plus dependency-ordered startup.
//!
//! Everything the harness can do is contributed by a plugin. The kernel knows
//! nothing about sessions, models, or tools; it only knows how to order and
//! apply plugins and how to hand them each other's services.

mod bundle;
mod config;
mod ctx;
mod error;
mod kernel;
mod plugin;
mod validate;

pub use bundle::{assemble, Assembly, Bundle, BundleEntry, Factory, PluginKind, Registry};
pub use config::{merge_patch, ConfigLayers};
pub use ctx::{Ctx, Scope, Services};
pub use error::{BundleError, KernelError, Result};
pub use kernel::{
    build, valid_plugin_id, BuildReport, Builder, Kernel, PluginFailure, SkippedPlugin,
};
pub use plugin::{Mounted, Plugin};
