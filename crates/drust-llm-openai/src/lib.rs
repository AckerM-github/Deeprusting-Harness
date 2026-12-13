//! OpenAI 兼容 chat-completions 传输层。
//!
//! 线上格式是通用的 `POST {base_url}/chat/completions` + `stream: true`，SSE 携带
//! `chat.completion.chunk` 对象；OpenAI 与 DeepSeek 都说这套协议，因此一份实现覆盖两者，
//! 差异只在 base URL 与模型。模块拆分保证协议逻辑可离线测试：`wire` 把 `ModelRequest`
//! 变成 JSON，`sse` 把响应字节变成 `LlmEvent` 与 `ModelReply`，`provider` 把它们接到 HTTP。

pub mod config;
pub mod factory;
pub mod provider;
pub mod sse;
pub mod wire;

/// OpenAI 兼容端点的配置。
pub use config::OpenAiConfig;
/// OpenAI 官方端点的 provider 工厂。
pub use factory::{resolve_api_key, OpenAiFactory, DEFAULT_BASE_URL};
/// HTTP 流式 provider。
pub use provider::OpenAiProvider;
