use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::error::LlmError;
use crate::types::{LlmEvent, ModelReply, ModelRequest};

/// A streaming model provider.
///
/// Implementations send deltas through `tx` as they arrive and return the
/// fully assembled reply at the end. Dropping the receiver is not an error on
/// the caller side: the provider must detect the failed send, stop consuming
/// the upstream response, and return [`LlmError::Cancelled`].
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Stable provider id used in logs and session events.
    fn name(&self) -> &str;

    /// Stream one model call.
    async fn stream(
        &self,
        request: ModelRequest,
        tx: mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError>;
}
