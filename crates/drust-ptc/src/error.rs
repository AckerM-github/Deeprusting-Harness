//! PTC 侧的失败类型。
//!
//! 只描述「程序没跑成」的原因：工具本身以错误结果结束时，结果会经
//! `ToolReply::is_error` 回灌给程序而不是让 runner 失败；沙箱与审批的拒绝发生在
//! 本 crate 之外，也不在这里。

use thiserror::Error;

/// `run_code` 一次执行失败的原因。
#[derive(Debug, Error)]
pub enum PtcError {
    /// 找不到 node 可执行文件（PATH 与 `%ProgramFiles%\nodejs\node.exe` 都没有）。
    #[error("node executable not found; install node or give NodeRunner an explicit path")]
    NodeUnavailable,
    /// 子进程启动、管道读写或临时文件等 IO 失败。
    #[error("code runner io failure: {0}")]
    Io(String),
    /// 整段程序超出调用方给的时限，子进程已被杀掉。
    #[error("code program timed out after {0} ms")]
    Timeout(u64),
    /// 程序运行期间整个 turn 被取消，子进程已被杀掉。
    #[error("code program was cancelled")]
    Cancelled,
    /// 子进程输出不符合行 JSON 协议，或在没有结束行的情况下退出。
    #[error("code runner protocol failure: {0}")]
    Protocol(String),
    /// 程序试图调用白名单之外的工具。
    #[error("tool {0:?} is not allowed inside run_code")]
    ToolNotAllowed(String),
    /// 工具注册表执行失败（未注册、参数错、IO 等）。
    #[error("tool call failed: {0}")]
    Tool(String),
    /// `run_code` 的参数不是 `{ "code": "…" }`。
    #[error("invalid run_code arguments: {0}")]
    InvalidArguments(String),
}

/// PTC 层结果别名，等价于 `std::result::Result<T, PtcError>`。
pub type Result<T> = std::result::Result<T, PtcError>;
