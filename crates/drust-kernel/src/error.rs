//! Kernel failures.

use thiserror::Error;

/// What can go wrong while assembling or running the kernel.
#[derive(Debug, Error)]
pub enum KernelError {
    /// A plugin listed a dependency that is not mounted.
    #[error("plugin {plugin} requires unknown plugin {missing}")]
    UnknownRequirement {
        /// Plugin with the requirement.
        plugin: String,
        /// Requirement that is not mounted.
        missing: String,
    },
    /// The dependency graph has a cycle.
    #[error("plugin dependency cycle through {0}")]
    Cycle(String),
    /// Two entries share an id.
    #[error("plugin {0} is mounted twice")]
    Duplicate(String),
    /// A plugin failed to apply.
    #[error("plugin {id} failed to apply: {source}")]
    Apply {
        /// Plugin id.
        id: String,
        /// Underlying failure.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A plugin asked for a service nobody provides.
    #[error("service {service} is not registered")]
    MissingService {
        /// Type name of the missing service.
        service: &'static str,
    },
    /// A plugin configuration does not match the schema the plugin declared.
    #[error("plugin {plugin} has invalid config at {pointer}: {message}")]
    Config {
        /// Plugin whose configuration is invalid.
        plugin: String,
        /// JSON Pointer into the mounted configuration, for example
        /// `/plugins/0/config/approval`.
        pointer: String,
        /// Human-readable reason from the schema subset validator.
        message: String,
    },
    /// A non-fail-fast build could not apply a single plugin.
    #[error("no plugin was applied ({failed} failed, {skipped} skipped)")]
    NothingApplied {
        /// Plugins whose `apply` failed.
        failed: usize,
        /// Plugins skipped for missing optional requirements.
        skipped: usize,
    },
    /// An explicit ordering hint names a plugin that is not mounted.
    #[error("plugin {plugin} orders against unknown plugin {target}")]
    UnknownOrderTarget {
        /// Plugin that declared the hint.
        plugin: String,
        /// Hint target that is not mounted.
        target: String,
    },
    /// A bundle could not be parsed or assembled.
    #[error("bundle composition failed: {0}")]
    Bundle(#[from] BundleError),
}

/// What can go wrong while parsing or assembling a bundle.
///
/// These are wrapped into `KernelError::Bundle`; the messages are English so
/// they can surface in logs and CLI output unchanged.
#[derive(Debug, Error)]
pub enum BundleError {
    /// The bundle text is not valid TOML. The TOML parser reports line and
    /// column numbers in this message.
    #[error("invalid bundle TOML: {0}")]
    Toml(#[from] toml::de::Error),
    /// One layer lists the same plugin id twice.
    #[error("bundle entry {id} appears twice in one layer")]
    DuplicateId {
        /// Id that repeats.
        id: String,
    },
    /// A later layer changed an entry's plugin factory name.
    #[error("bundle entry {id} changed its plugin from {from} to {to}")]
    PluginChanged {
        /// Patched entry id.
        id: String,
        /// Factory named by the earlier layer.
        from: String,
        /// Factory named by the later layer.
        to: String,
    },
    /// A declared id is not a valid plugin id.
    #[error("bundle entry id {id:?} is not a valid plugin id")]
    InvalidId {
        /// Rejected id.
        id: String,
    },
    /// A critical entry names a factory nobody registered.
    #[error("bundle entry {id} uses unknown plugin factory {plugin}")]
    MissingFactory {
        /// Entry missing a factory.
        id: String,
        /// Factory name that is not registered.
        plugin: String,
    },
    /// A factory built a plugin whose id does not match the declared id.
    #[error(
        "plugin id mismatch: bundle entry declares {declared} but the plugin reports {actual}"
    )]
    IdMismatch {
        /// Id declared in the bundle.
        declared: String,
        /// Id reported by the built plugin.
        actual: String,
    },
    /// A factory rejected its configuration.
    #[error("factory for bundle entry {id} failed: {source}")]
    Factory {
        /// Entry whose factory failed.
        id: String,
        /// Underlying factory failure, kept unchanged for the caller.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// An ordering hint points at a plugin that is not part of the assembly.
    #[error("bundle entry {id} orders against unknown plugin {target}")]
    UnknownOrderTarget {
        /// Entry that declared the hint.
        id: String,
        /// Hint target that does not exist in the assembly.
        target: String,
    },
}

/// Shorthand for kernel results.
pub type Result<T> = std::result::Result<T, KernelError>;
