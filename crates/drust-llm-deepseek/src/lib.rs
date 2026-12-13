//! DeepSeek provider。
//!
//! DeepSeek 说 OpenAI chat-completions 协议，因此本 crate 只是一个薄适配层：复用
//! `drust-llm-openai` 的传输，只补上 deepseek 的注册类型、默认端点和凭据查找。
//! 从其他 OpenAI 兼容厂商切到 DeepSeek 只改配置，不改代码。

pub mod factory;
pub mod provider;

/// 注册表工厂。
pub use factory::{resolve_api_key, DeepSeekFactory};
/// 以 deepseek 名字上报的 provider。
pub use provider::DeepSeekProvider;
