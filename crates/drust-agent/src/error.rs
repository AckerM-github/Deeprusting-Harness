//! 循环的失败类型：一次 run 为什么停下。
//!
//! 这里只定义错误语义，不决定是否重试、也不直接落盘：日志层错误原样透传为
//! `AgentError::Session`，provider 失败保留 `LlmError` 的语义。把错误映射成
//! `run.finished` 的 status 与 reason 是 runner 的职责。

use thiserror::Error;

use drust_llm::LlmError;
use drust_session::SessionError;

use crate::interceptor::InterceptorError;

/// 让一次 run 无法继续的原因。
#[derive(Debug, Error)]
pub enum AgentError {
    /// 日志写入或读取失败。
    #[error(transparent)]
    Session(#[from] SessionError),
    /// provider 在开始流式输出前或流式过程中失败。
    #[error("provider failed: {0}")]
    Provider(#[from] LlmError),
    /// 发起新 run 时 prompt 为空（只有空白字符也算空）。
    #[error("a fresh run requires a non-empty prompt")]
    EmptyPrompt,
    /// turn 被取消（用户或宿主翻掉了取消标志）。
    #[error("turn cancelled")]
    Cancelled,
    /// 要求续跑，但日志里没有未完成的 run。
    #[error("no unfinished run to resume")]
    NothingToResume,
    /// 每轮开头的拦截链快照无效（重名、未知依赖或依赖环）。
    #[error(transparent)]
    Interceptor(#[from] InterceptorError),
}

/// 循环结果的简写别名。
pub type Result<T> = std::result::Result<T, AgentError>;
