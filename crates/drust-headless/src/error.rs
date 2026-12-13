//! headless 的错误类型。
//!
//! 一次 headless 运行在启动或收尾阶段可能失败的所有原因都收敛到 [`HeadlessError`]；
//! 下层错误（IO、会话日志、provider、agent loop、工具、MCP、preset）用 thiserror 的
//! `#[from]` 直接透传，保留原始错误文本，方便调用方只匹配大类和展示细节。

use thiserror::Error;

/// 会阻止 headless 一轮启动或收尾的任何错误。
#[derive(Debug, Error)]
pub enum HeadlessError {
    /// 会话日志以外的文件系统错误。
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// 会话日志读写失败（由 drust-session 透传）。
    #[error(transparent)]
    Session(#[from] drust_runtime::drust_session::SessionError),
    /// provider 构造失败（未知 kind、缺 api key 等）。
    #[error(transparent)]
    Provider(#[from] drust_runtime::drust_llm::LlmError),
    /// agent loop 失败。
    #[error(transparent)]
    Agent(#[from] drust_agent::AgentError),
    /// 工具注册表构造失败。
    #[error(transparent)]
    Tools(#[from] drust_runtime::drust_tools::ToolError),
    /// 找不到可用的 home / 数据目录。
    #[error("cannot determine the data directory; set DRUST_HOME")]
    NoHome,
    /// 会话 id 解析失败。
    #[error("invalid session id {0:?}")]
    InvalidSessionId(String),
    /// 数据目录下没有这个会话。
    #[error("no session {0}")]
    UnknownSession(String),
    /// 会话正被另一个写者持有锁，需要等当前 turn 结束后再试。
    #[error("session {0} is being written: try again after the current turn")]
    SessionBusy(String),
    /// 当前会话状态下这个调用不成立（调用方用法错误）。
    #[error("{0}")]
    BadUsage(String),
    /// MCP server 配置或连接失败。
    #[error("mcp: {0}")]
    Mcp(String),
    /// preset 装载或组装失败。
    #[error("preset: {0}")]
    Preset(String),
}

/// headless 各入口统一使用的结果别名。
pub type Result<T> = std::result::Result<T, HeadlessError>;
