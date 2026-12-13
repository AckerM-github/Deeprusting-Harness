//! Sandbox seam: what a sandbox may allow and how one command is launched.
//!
//! The crate is deliberately platform-neutral: it contains no Windows (or any
//! other OS) API calls. Concrete enforcement lives in sibling crates such as
//! `drust-sandbox-windows`; [`PathGuardSandbox`] is the portable fallback that
//! enforces the path policy and refuses to spawn.
//!
//! There are two layers:
//!
//! * policy — [`SandboxMode`], [`PathAccess`] and the free function
//!   [`check_path`], which decides whether a *canonicalised* path may be
//!   accessed in a mode. Both shipped implementations delegate to it so the
//!   policy has exactly one definition.
//! * execution — the [`Sandbox`] trait and [`CommandSpec`]/[`CommandOutput`].
//!   [`Sandbox::run`] is synchronous and blocking by design: the caller decides
//!   whether to move it onto a worker thread.
//!
//! Every failure is fail-closed. An implementation must return
//! [`SandboxError`] instead of silently falling back to an unconfined run.

mod error;
mod path;
mod path_guard;
mod spec;
mod unrestricted;

#[cfg(test)]
mod test_support;

pub use error::SandboxError;
pub use path::check_path;
pub use path_guard::PathGuardSandbox;
pub use spec::{CommandOutput, CommandSpec, PathAccess, SandboxMode};
pub use unrestricted::Unrestricted;

use std::path::Path;

/// A sandbox that can answer path questions and run one command.
///
/// Implementations are `Send + Sync` so a session can share one value across
/// worker threads. `run` blocks the calling thread until the child exits or its
/// timeout elapses.
pub trait Sandbox: Send + Sync {
    /// Stable name of the implementation, e.g. `"unrestricted"`.
    fn name(&self) -> &'static str;

    /// The mode this sandbox enforces.
    fn mode(&self) -> SandboxMode;

    /// Check whether `path` may be accessed with `access`.
    ///
    /// Must fail closed: anything not explicitly allowed is [`SandboxError::Denied`].
    fn check_path(&self, path: &Path, access: PathAccess) -> Result<(), SandboxError>;

    /// Run one command, capturing stdout and stderr.
    ///
    /// A command that exceeds [`CommandSpec::timeout_ms`] is killed and reported
    /// as [`CommandOutput { timed_out: true, status: None, .. }`], not as an
    /// error: the partial output is still useful. [`SandboxError::Timeout`] is
    /// reserved for the case where the timeout could not be *enforced*.
    ///
    /// [`CommandOutput { timed_out: true, status: None, .. }`]: CommandOutput
    fn run(&self, spec: &CommandSpec) -> Result<CommandOutput, SandboxError>;
}
