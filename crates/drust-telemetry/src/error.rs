//! 遥测哈希与写入时抛出的错误类型。

use std::io;

/// 哈希或写入遥测时可能出错的一切情况。
#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    /// 文件系统失败。
    #[error("telemetry io failed: {0}")]
    Io(#[from] io::Error),

    /// 记录无法序列化为 JSON 或无法从 JSON 解析。
    #[error("telemetry json failed: {0}")]
    Json(#[from] serde_json::Error),
}

/// 遥测结果类型的便捷别名。
pub type Result<T> = std::result::Result<T, TelemetryError>;
