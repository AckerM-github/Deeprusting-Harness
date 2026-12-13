use thiserror::Error;

/// 模型 provider 可能失败的所有情况。
#[derive(Debug, Error)]
pub enum LlmError {
    /// 请求无法构建，或无法交给传输层。
    #[error("http error: {0}")]
    Http(String),
    /// provider 返回了非成功状态码。
    #[error("provider returned status {code}: {body}")]
    Status {
        /// HTTP 状态码。
        code: u16,
        /// 响应体，为可读性做了截断。
        body: String,
    },
    /// 某个响应分块无法解析成预期形状。
    #[error("decode error: {0}")]
    Decode(String),
    /// provider 或请求配置违反了线上协议契约。
    #[error("protocol error: {0}")]
    Protocol(String),
    /// 传输层在 HTTP 状态码之下失败（连接、读 body）。
    #[error("transport error: {0}")]
    Transport(String),
    /// 消费端 drop 了事件接收端，流式中止。
    #[error("model stream cancelled")]
    Cancelled,
    /// 请求的 spec kind 没有注册任何 provider。
    #[error("unknown provider kind {kind:?}: known kinds are {}", known.join(", "))]
    UnknownProvider {
        /// 请求的 kind，保持 spec 里的原样。
        kind: String,
        /// 所有已注册的 kind，已排序。
        known: Vec<String>,
    },
}
