//! OpenAI-compatible chat-completions transport.
//!
//! The wire format is the common `POST {base_url}/chat/completions` request
//! with `stream: true` and server-sent events carrying `chat.completion.chunk`
//! objects. Both OpenAI and DeepSeek speak it, so one implementation covers
//! both; only the base URL and model differ.
//!
//! The module split keeps the interesting logic testable without a network:
//! [`wire`] turns a [`drust_llm::ModelRequest`] into JSON, [`sse`] turns
//! response bytes into [`drust_llm::LlmEvent`]s and a
//! [`drust_llm::ModelReply`], and [`provider`] glues them to HTTP.

pub mod config;
pub mod provider;
pub mod sse;
pub mod wire;

pub use config::OpenAiConfig;
pub use provider::OpenAiProvider;
