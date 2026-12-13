//! 会话日志抛出的错误。
//!
//! 所有错误都携带足够的定位信息（行号、seq、路径），使损坏日志可以被报告而不是
//! 静默丢弃；io 错误通过 `#[from]` 直接转换，其余错误由校验点手工构造。

use std::io;
use std::path::PathBuf;

/// 创建、追加或重放会话时可能出错的一切情况。
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// 文件系统失败。
    #[error("session io failed: {0}")]
    Io(#[from] io::Error),

    /// 某一行不是合法 JSON，或不符合 schema。
    #[error("session log is corrupt at line {line}: {source}")]
    Corrupt {
        /// 1-based 行号（header 是第 1 行）。
        line: u64,
        /// 底层解析错误。
        source: serde_json::Error,
    },

    /// 某一行超过 32 MiB 上限。
    #[error("session line is {bytes} bytes, above the {limit} byte limit")]
    LineTooLarge {
        /// 实际观测到的长度。
        bytes: usize,
        /// 配置的上限。
        limit: usize,
    },

    /// header 不满足 schema。
    #[error("invalid session header: {0}")]
    Header(String),

    /// 事件不满足 schema 或其关联规则。
    #[error("invalid session event at seq {seq}: {reason}")]
    Event {
        /// 出错事件的 seq。
        seq: u64,
        /// 具体哪里不对。
        reason: String,
    },

    /// 另一个写者持有该会话的锁。
    #[error("session is locked by another writer: {0}")]
    Locked(PathBuf),

    /// 日志里没有 header 行。
    #[error("session log is empty: {0}")]
    Empty(PathBuf),
}

impl SessionError {
    /// 构造“日志损坏”错误的便捷方法。
    pub fn corrupt(line: u64, source: serde_json::Error) -> Self {
        SessionError::Corrupt { line, source }
    }
}

/// 会话日志结果的便捷别名。
pub type Result<T> = std::result::Result<T, SessionError>;
