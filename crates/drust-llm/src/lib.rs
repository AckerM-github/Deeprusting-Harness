//! Provider-neutral model interface.
//!
//! This crate owns the values that cross the model boundary: a
//! [`ModelRequest`] going out, a [`ModelReply`] coming back, and
//! [`LlmEvent`] deltas streamed while the reply is still being assembled. It
//! knows nothing about HTTP or any specific vendor; transport implementations
//! live in sibling crates such as `drust-llm-openai`.
//!
//! The contract is deliberately small. A provider either returns the fully
//! assembled reply once the stream ends, or fails with an [`LlmError`]. If the
//! event receiver is dropped the provider must stop consuming the upstream
//! response and report [`LlmError::Cancelled`].
//!
//! Provider selection is configuration, not code: a [`ProviderSpec`] names the
//! registry kind, model, endpoint and credential, and a
//! [`ProviderRegistry`] maps that kind to a [`ProviderFactory`] that builds the
//! transport.

pub mod error;
pub mod provider;
pub mod registry;
pub mod spec;
pub mod types;

pub use error::LlmError;
pub use provider::LlmProvider;
pub use registry::{ProviderFactory, ProviderRegistry, ProviderSpec};
pub use types::{LlmEvent, ModelReply, ModelRequest, ToolCall, ToolSpec, Usage};
