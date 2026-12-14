use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::error::LlmError;
use crate::types::{LlmEvent, ModelReply, ModelRequest};

/// 流式模型 provider。
///
/// 实现按到达顺序通过 `tx` 发送增量，最后返回组装完成的回复。接收端被 drop
/// 对调用方不算错误：provider 必须检测到 send 失败，停止消费上游响应并返回
/// [`LlmError::Cancelled`]。
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// 稳定的 provider ID；注入实例时用于日志与会话事件，从候选构建时
    /// `model.selected` 记注册表 kind。
    fn name(&self) -> &str;

    /// 流式执行一次模型调用。
    ///
    /// # Errors
    ///
    /// 传输、解码、协议或取消（[`LlmError::Cancelled`]）失败时返回错误；
    /// 此时 [`ModelReply`] 不可用。
    async fn stream(
        &self,
        request: ModelRequest,
        tx: mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError>;
}
