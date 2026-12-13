//! 工具侧错误：一次工具调用在产出结果之前失败的原因。
//!
//! 这里只有错误类型，不含任何工具实现或 IO。
//! 错误文本会进入模型的视野（作为 tool.result 的正文），所以保持简短、可读。

use thiserror::Error;

/// 一次工具调用在产出结果之前失败的原因。
///
/// 这些变体是给调用方（loop / 宿主）做分类用的；具体文案经 `Display` 后可能直接展示给模型。
#[derive(Debug, Error)]
pub enum ToolError {
    /// 模型给的参数无法使用（缺字段、类型错、越界等）。
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    /// 工具名没有注册过。
    #[error("unknown tool: {0}")]
    Unknown(String),
    /// 同一个名字被注册了两次。
    #[error("tool {0} is registered twice")]
    Duplicate(String),
    /// 路径或资源不存在。
    #[error("not found: {0}")]
    NotFound(String),
    /// 文件系统或子进程失败。
    #[error("io failure: {0}")]
    Io(String),
    /// 策略（沙箱、权限、veto）拒绝执行。
    #[error("denied: {0}")]
    Denied(String),
    /// 超时；载荷是毫秒数。
    #[error("timed out after {0} ms")]
    Timeout(u64),
    /// 工具运行期间整个 turn 被取消。
    #[error("cancelled")]
    Cancelled,
}

/// 工具层结果别名，等价于 `Result<T, ToolError>`。
pub type Result<T> = std::result::Result<T, ToolError>;
