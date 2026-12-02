//! Failures while loading and assembling a preset.

use std::path::PathBuf;

use thiserror::Error;

use drust_kernel::{BundleError, KernelError};

/// What can go wrong while loading a preset.
///
/// Every variant carries enough context to point at the offending layer file,
/// so a host can report it without guessing.
#[derive(Debug, Error)]
pub enum PresetError {
    /// A preset file exists but could not be read.
    #[error("failed to read preset file {path}: {source}")]
    Io {
        /// File that could not be read.
        path: PathBuf,
        /// Operating system failure.
        #[source]
        source: std::io::Error,
    },
    /// A preset layer file is not valid TOML, or its rows cannot be composed
    /// into a kernel (invalid id, unknown order target, missing critical
    /// factory, rejected plugin configuration).
    #[error("invalid preset file {path}: {message}")]
    Toml {
        /// File the failure belongs to.
        path: PathBuf,
        /// English description of the failure.
        message: String,
    },
    /// No built-in preset carries the requested name.
    #[error("unknown preset {name:?}; built-in presets are \"standard\" and \"minimal\"")]
    UnknownPreset {
        /// Requested preset name.
        name: String,
    },
    /// Composing the compiled-in preset failed; there is no user file to
    /// attribute the failure to.
    #[error(transparent)]
    Bundle(#[from] BundleError),
    /// The kernel failed to apply a plugin.
    #[error(transparent)]
    Kernel(#[from] KernelError),
    /// The assembled kernel does not provide the service the preset needs.
    #[error("preset requires service {service}, which the kernel does not provide")]
    MissingService {
        /// Type name of the missing service.
        service: &'static str,
    },
    /// A lock shared by the preset layer was poisoned while tools were being
    /// registered or read.
    #[error("a lock shared by the preset layer was poisoned")]
    Poisoned,
}
