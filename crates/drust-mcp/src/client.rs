//! A stateful MCP client: handshake, tool discovery and tool calls.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::error::McpError;
use crate::protocol::{self, CallToolResult, McpTool};
use crate::transport::McpTransport;

/// One conversation with a single MCP server.
///
/// Clones are cheap: hosts share one client through an `Arc`. Requests are
/// numbered from one and must be answered in order, which the transport
/// enforces by serializing roundtrips.
pub struct McpClient {
    server: String,
    transport: Arc<dyn McpTransport>,
    next_id: AtomicU64,
}

impl McpClient {
    /// Handshake with a freshly connected server and return a client for it.
    ///
    /// Sends `initialize` and, once that succeeds, the
    /// `notifications/initialized` notification the protocol requires.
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

    /// Name of the server this client talks to.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// Ask the server which tools it offers.
    pub async fn list_tools(&self) -> Result<Vec<McpTool>, McpError> {
        let response = self.request("tools/list", json!({})).await?;
        protocol::parse_tools(&response)
    }

    /// Call one of the server's tools with `arguments`.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<CallToolResult, McpError> {
        let params = json!({ "name": name, "arguments": arguments });
        let response = self.request("tools/call", params).await?;
        protocol::parse_call_tool_result(&response)
    }

    /// Allocate the next request id and complete one roundtrip.
    async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.transport
            .roundtrip(protocol::request(id, method, params))
            .await
    }
}
