//! DeepSeek provider.
//!
//! DeepSeek speaks the OpenAI chat-completions protocol, so this crate is a thin
//! adapter: it reuses the transport in drust-llm-openai and only adds the
//! deepseek registry kind, its default endpoint, and the credential lookup.
//! Switching from another OpenAI-compatible vendor to DeepSeek therefore changes
//! configuration, not code.

pub mod factory;
pub mod provider;

pub use factory::DeepSeekFactory;
pub use provider::DeepSeekProvider;
