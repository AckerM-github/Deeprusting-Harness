//! Anthropic Messages API transport.
//!
//! Anthropic differs from the OpenAI chat-completions wire in two visible ways:
//! tools are first-class content blocks (tool_use on the assistant side,
//! tool_result on the user side), and the system prompt is a top-level field
//! instead of a message. Both differences are absorbed here, in [wire] for the
//! request and [sse] for the streamed response, so the native message model in
//! drust-core does not need Anthropic-specific variants.
//!
//! The module split mirrors drust-llm-openai: [wire] turns a ModelRequest into
//! JSON, [sse] turns response bytes into LlmEvents and a ModelReply, and
//! [provider] glues them to HTTP.

pub mod config;
pub mod factory;
pub mod provider;
pub mod sse;
pub mod wire;

pub use config::AnthropicConfig;
pub use factory::AnthropicFactory;
pub use provider::AnthropicProvider;
