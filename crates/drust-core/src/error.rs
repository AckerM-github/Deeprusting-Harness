use thiserror::Error;

/// 核心值校验失败时返回的错误。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CoreError {
    /// ID 不符合其所属类型的文法。
    #[error("invalid {kind} id {value}: {reason}")]
    InvalidId {
        /// 失败的 ID 家族（session/run/turn/step/call/message/trace）。
        kind: &'static str,
        /// 出错的原始输入，为可读性做了截断。
        value: String,
        /// 被拒绝的原因。
        reason: &'static str,
    },
    /// 消息违反了 role/part 约束。
    #[error("invalid message {id}: {reason}")]
    InvalidMessage {
        /// 出错消息的 ID。
        id: String,
        /// 被破坏的规则说明。
        reason: String,
    },
}

/// 核心库结果的便捷别名。
pub type Result<T> = std::result::Result<T, CoreError>;
