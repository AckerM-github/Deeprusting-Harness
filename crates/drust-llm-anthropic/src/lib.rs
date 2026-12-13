//! Anthropic Messages API 传输层。
//!
//! 与 OpenAI 的可见差异：工具是一等内容块（assistant 侧 tool_use、user 侧 tool_result），
//! system prompt 是顶层字段。差异都在本 crate 内吸收（请求在 `wire`、响应在 `sse`），
//! drust-core 的原生消息模型因此不需要 Anthropic 专属变体。模块拆分与 drust-llm-openai
//! 对齐：`wire` 拼 JSON，`sse` 把字节变成 `LlmEvent`/`ModelReply`，`provider` 接到 HTTP。

pub mod config;
pub mod factory;
pub mod provider;
pub mod sse;
pub mod wire;

/// Messages API 的配置。
pub use config::AnthropicConfig;
/// 注册表工厂。
pub use factory::{resolve_api_key, AnthropicFactory};
/// HTTP 流式 provider。
pub use provider::AnthropicProvider;
