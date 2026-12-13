//! MCP 桥接的失败类型。
//!
//! 错误按「进程/传输/协议/业务」分层：spawn 与 Closed 属于传输层，Protocol 与
//! Rpc 属于 JSON-RPC 语义层，Config 属于配置解析。上层可据此决定是跳过该
//! server 还是让整体装配失败。

use thiserror::Error;

/// MCP 客户端可能返回的全部错误。
#[derive(Debug, Error)]
pub enum McpError {
    /// server 进程无法启动。
    #[error("failed to spawn {command}: {message}")]
    Spawn {
        /// 启动失败的命令。
        command: String,
        /// 操作系统给出的错误文本。
        message: String,
    },
    /// 请求在时限内没有收到响应。
    #[error("timed out waiting for the mcp server")]
    Timeout,
    /// server 进程退出或关闭了 stdout。
    #[error("mcp server closed the transport")]
    Closed,
    /// 线上消息不是合法 JSON，或无法编码。
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// 消息不符合 JSON-RPC 或 MCP 的约定。
    #[error("protocol error: {0}")]
    Protocol(String),
    /// server 用 JSON-RPC 错误对象作答。
    #[error("rpc error {code}: {message}")]
    Rpc {
        /// JSON-RPC 错误码。
        code: i64,
        /// 可读的错误消息。
        message: String,
    },
    /// 配置无法读取或内容非法。
    #[error("config error: {0}")]
    Config(String),
}
