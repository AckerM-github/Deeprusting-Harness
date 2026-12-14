//! 与 provider 无关的模型接口。
//!
//! 本 crate 拥有所有跨模型边界的值：发出的 [`ModelRequest`]、返回的
//! [`ModelReply`]，以及回复组装期间流式推送的 [`LlmEvent`] 增量。它不了解
//! HTTP，也不了解任何具体厂商；传输实现放在同级 crate（如 `drust-llm-openai`）。
//!
//! 契约刻意保持很小：provider 要么在流结束后返回完整回复，要么以 [`LlmError`]
//! 失败。若事件接收端被 drop，provider 必须停止消费上游响应并返回
//! [`LlmError::Cancelled`]。
//!
//! provider 的选择是配置而不是代码：[`ProviderSpec`] 给出注册表 kind、模型、
//! 端点与凭据，[`ProviderRegistry`] 把 kind 映射到负责构建传输层的
//! [`ProviderFactory`]；每个工厂同时声明展示名、默认端点与配置 schema，
//! 供宿主展示与校验。

pub mod error;
pub mod provider;
pub mod registry;
pub mod spec;
pub mod types;

pub use error::LlmError;
pub use provider::LlmProvider;
pub use registry::{
    provider_row_schema, ProviderFactory, ProviderMetadata, ProviderRegistry, ProviderSpec,
};
pub use types::{LlmEvent, ModelReply, ModelRequest, ToolCall, ToolSpec, Usage};
