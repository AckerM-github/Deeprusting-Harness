//! The provider registry facade.
//!
//! Re-exported here so the runtime and the CLIs can share one import path for
//! provider selection while the implementation lives in crate::spec.

pub use crate::spec::{ProviderFactory, ProviderRegistry, ProviderSpec};
