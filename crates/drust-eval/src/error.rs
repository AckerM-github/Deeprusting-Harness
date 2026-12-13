//! 加载夹具时抛出的错误。
//!
//! 错误信息带上文件路径与 1-based 行号，夹具维护者可以直接定位坏行。

use std::path::PathBuf;

use thiserror::Error;

/// 把夹具文件变成 ReplayProvider 时可能出的一切问题。
#[derive(Debug, Error)]
pub enum EvalError {
    /// 夹具文件读不出来。
    #[error("fixture io error: {0}")]
    Io(#[from] std::io::Error),
    /// 某一行不是 JSON，或者不是一条录制。
    #[error("fixture {path}: line {line}: {message}")]
    Fixture {
        /// 坏行所在的文件。
        path: PathBuf,
        /// 文件内的 1-based 行号。
        line: usize,
        /// 解析器反对的地方。
        message: String,
    },
}
