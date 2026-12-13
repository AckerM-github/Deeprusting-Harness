//! 委派失败的错误类型。
//!
//! 这里只定义错误本身，不负责重试或降级：是否把失败展示给调用方由上层工具决定。
//! 子会话日志失败与子 run 失败各自包成独立变体，便于调用方区分「会话没建起来」
//! 与「会话建了但运行失败」。

use thiserror::Error;

/// spawn 或运行子代理失败的原因。
#[derive(Debug, Error)]
pub enum TeamError {
    /// 委派树已经达到配置的最大深度。
    #[error(
        "subagent depth limit reached: the maximum delegation depth is {max}, so no child session was created"
    )]
    DepthExceeded {
        /// 配置的最大委派深度。
        max: u32,
    },
    /// 子会话日志无法创建或写入。
    #[error(transparent)]
    Session(#[from] drust_session::SessionError),
    /// 子代理的 agent run 失败。
    #[error(transparent)]
    Agent(#[from] drust_agent::AgentError),
    /// 会话目录无法准备。
    #[error("could not prepare the sessions directory: {0}")]
    Io(#[from] std::io::Error),
    /// 父 turn 被取消，子代理随之停止。
    #[error("the subagent was cancelled together with its parent turn")]
    Cancelled,
    /// 运行时不认识这个名字，或该子代理已进入终态。
    #[error("no running subagent named {name}")]
    UnknownAgent {
        /// 调用方使用的名字。
        name: String,
    },
}

/// 委派结果的简写别名。
pub type Result<T> = std::result::Result<T, TeamError>;
