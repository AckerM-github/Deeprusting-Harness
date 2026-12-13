//! Presets: declarative plugin bundles assembled into a ready kernel.
//!
//! A preset is a named bundle in the [`drust_kernel`] bundle format plus a
//! layering rule. The built-in presets are compiled in from the repository's
//! `presets/` directory (see [`builtin_names`]), then optionally patched by
//! user files in a data directory:
//!
//! 1. the built-in preset;
//! 2. `presets/<name>.toml` under the data directory, when it exists;
//! 3. `plugins.toml` under the data directory, when it exists.
//!
//! A later layer patches an earlier one by repeating a plugin id: its config is
//! merge-patched, its `critical` flag is or-ed, its `before`/`after` lists
//! are replaced only when the later layer names some, and the row keeps the
//! position of its first appearance. Nothing is ever written back, so loading
//! the same preset twice yields the same result and creates no files.
//!
//! [`load`] assembles the layers, builds the kernel, and returns a
//! [`Preset`] that exposes the applied plugin ids and the shared tool
//! registry. The built-in tool plugins ([crate::FsTools], [crate::ShellTools])
//! find each other through [`ToolHost`], a kernel service holding the tool
//! registry every tool plugin registers into.
//!
//! Rows carry a `kind`: [`load`] mounts only `tool` rows, while runtime rows
//! are assembled by the runtime factory registry. [`layers`] returns the raw
//! layered bundles for hosts that assemble both families themselves.

pub mod error;
pub mod host;
pub mod preset;
pub mod tools;

pub use error::PresetError;
pub use host::ToolHost;
pub use preset::{builtin_names, layers, load, load_with, Preset, PresetOptions};
pub use tools::{FsTools, NoopPlugin, ShellTools, WebTools};

/// Plugin factories for the presets this crate ships.
///
/// "fs" builds [`FsTools`], "shell" builds [`ShellTools`], "web_fetch" builds
/// [`WebTools`], and "noop" builds a [`NoopPlugin`] with id `tool-noop` that
/// registers nothing. A factory
/// rejects a configuration it cannot parse; the failure carries the plugin id
/// and surfaces as [`PresetError::Kernel`] (or, for a user layer,
/// [`PresetError::Toml`] with the offending file's path).
pub fn factory_registry() -> drust_kernel::Registry {
    tools::factory_registry()
}
