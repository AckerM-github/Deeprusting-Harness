//! 单个 MCP server 的有状态客户端：握手、列工具、调工具。
//!
//! 只负责 JSON-RPC 请求的语义与 id 分配，不做进程管理（那是 transport 与 host
//! 的职责）；请求 id 从 1 起单调递增，同一时刻只允许一个往返，由传输层串行化。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::error::McpError;
use crate::protocol::{self, CallToolResult, McpTool};
use crate::transport::McpTransport;

/// 与单个 MCP server 的一次对话。
///
/// 克隆代价很低（host 通过 `Arc` 共享同一个客户端）。请求 id 从 1 开始编号，
/// 传输层把往返串行化，保证响应按序对上。
pub struct McpClient {
    server: String,
    transport: Arc<dyn McpTransport>,
    next_id: AtomicU64,
}

impl McpClient {
    /// 与刚连上的 server 握手，成功后返回可用的客户端。
    ///
    /// 先发 `initialize`，成功后再补发协议要求的 `notifications/initialized`
    /// 通知。
    ///
    /// # Errors
    ///
    /// 传输层失败返回 [`McpError::Closed`] / [`McpError::Timeout`]，读到非法
    /// JSON 行返回 [`McpError::Json`]；补发 initialized 通知失败同样报错。
    /// 本方法只要求握手请求有应答，不检查应答里的 error 成员。
    pub async fn start(
        server: String,
        transport: Arc<dyn McpTransport>,
    ) -> Result<Arc<Self>, McpError> {
        let client = Arc::new(Self {
            server,
            transport,
            next_id: AtomicU64::new(1),
        });
        let params = json!({
            "protocolVersion": protocol::PROTOCOL_VERSION,
            "clientInfo": {
                "name": "deeprusting",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {},
        });
        client.request("initialize", params).await?;
        client
            .transport
            .send(protocol::notification("notifications/initialized"))
            .await?;
        Ok(client)
    }

    /// 该客户端对话的 server 名。
    pub fn server(&self) -> &str {
        &self.server
    }

    /// 该客户端背后的 server 进程是否仍然存活。
    ///
    /// 内存版传输层恒为 true；stdio 传输层由后台监视任务在进程退出后置为 false。
    pub fn is_alive(&self) -> bool {
        self.transport.is_alive()
    }

    /// 底层传输层捕获的最近 stderr 内容；用于进程突然退出后的失败记录。
    pub fn stderr_tail(&self) -> String {
        self.transport.stderr_tail()
    }

    /// 询问 server 提供哪些工具。
    ///
    /// # Errors
    ///
    /// 语义同 [`McpClient::start`]：传输、超时、RPC 错误或 `tools/list` 响应
    /// 缺少 `tools` 数组时返回对应 [`McpError`]。
    pub async fn list_tools(&self) -> Result<Vec<McpTool>, McpError> {
        let response = self.request("tools/list", json!({})).await?;
        protocol::parse_tools(&response)
    }

    /// 用 `arguments` 调用该 server 的一个工具。
    ///
    /// # Errors
    ///
    /// 语义同 [`McpClient::start`]；工具自身的失败不会变成 `Err`，
    /// 而是出现在 [`CallToolResult::is_error`] 里。
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<CallToolResult, McpError> {
        let params = json!({ "name": name, "arguments": arguments });
        let response = self.request("tools/call", params).await?;
        protocol::parse_call_tool_result(&response)
    }

    /// 分配下一个请求 id 并完成一次完整往返。
    async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.transport
            .roundtrip(protocol::request(id, method, params))
            .await
    }
}
