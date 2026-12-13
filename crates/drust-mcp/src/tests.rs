//! client 与 adapter 的单元测试，全部通过脚本化的内存传输层驱动。
//!
//! 覆盖 JSON-RPC 往返、工具名清洗与截断、内容块拼接、错误映射、配置解析，
//! 以及「一个 server 失败不影响其他 server」的 connect_all 语义；不联网。

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use drust_tools::{valid_tool_name, Registry, Tool, ToolContext, ToolError};
use serde_json::{json, Value};

use crate::client::McpClient;
use crate::protocol::McpTool;
use crate::transport::{read_response_for, McpTransport, StdioTransport};
use crate::{
    connect_all_with, tool_name, McpError, McpServerConfig, McpSettings, McpStartupPolicy,
    McpToolAdapter, MAX_DESCRIPTION_CHARS, MAX_TOOL_NAME_LEN,
};

/// 回放预置响应、并记录收到过什么的传输层。
struct ScriptTransport {
    responses: Mutex<VecDeque<Value>>,
    requests: Mutex<Vec<Value>>,
    notifications: Mutex<Vec<Value>>,
    closed: AtomicBool,
}

impl ScriptTransport {
    /// 按顺序回放 `responses` 的传输层。
    fn new(responses: Vec<Value>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
            notifications: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
        }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    fn notifications(&self) -> Vec<Value> {
        self.notifications.lock().unwrap().clone()
    }
}

#[async_trait]
impl McpTransport for ScriptTransport {
    async fn roundtrip(&self, request: Value) -> Result<Value, McpError> {
        self.requests.lock().unwrap().push(request);
        if self.closed.load(Ordering::Relaxed) {
            return Err(McpError::Closed);
        }
        Ok(self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Value::Null))
    }

    async fn send(&self, notification: Value) -> Result<(), McpError> {
        self.notifications.lock().unwrap().push(notification);
        Ok(())
    }
}

fn response(id: u64, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: u64, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

async fn client_with(script: &Arc<ScriptTransport>) -> Arc<McpClient> {
    McpClient::start(
        "srv".to_string(),
        Arc::clone(script) as Arc<dyn McpTransport>,
    )
    .await
    .expect("handshake")
}

fn sample_tool(name: &str, description: &str) -> McpTool {
    McpTool {
        name: name.to_string(),
        description: description.to_string(),
        input_schema: json!({"type": "object"}),
    }
}

/// 握手先发 initialize，成功后再发 initialized 通知。
#[tokio::test]
async fn start_sends_initialize_then_initialized() {
    let script = Arc::new(ScriptTransport::new(vec![response(
        1,
        json!({"protocolVersion": "2024-11-05"}),
    )]));
    let client = client_with(&script).await;
    assert_eq!(client.server(), "srv");

    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["jsonrpc"], "2.0");
    assert_eq!(requests[0]["method"], "initialize");
    assert_eq!(requests[0]["params"]["protocolVersion"], "2024-11-05");
    assert_eq!(requests[0]["params"]["clientInfo"]["name"], "deeprusting");
    assert!(requests[0]["params"]["capabilities"].is_object());

    let notifications = script.notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0]["method"], "notifications/initialized");
    assert!(notifications[0].get("id").is_none());
}

/// tools/list 正确映射名称、描述与 schema，缺省时给出兜底值。
#[tokio::test]
async fn list_tools_maps_name_description_and_schema() {
    let script = Arc::new(ScriptTransport::new(vec![
        response(1, json!({})),
        response(
            2,
            json!({"tools": [
                {
                    "name": "read",
                    "description": "Read a file",
                    "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}}}
                },
                {"name": "bare"}
            ]}),
        ),
    ]));
    let client = client_with(&script).await;
    let tools = client.list_tools().await.expect("list tools");

    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].name, "read");
    assert_eq!(tools[0].description, "Read a file");
    assert_eq!(
        tools[0].input_schema["properties"]["path"]["type"],
        "string"
    );
    assert_eq!(tools[1].name, "bare");
    assert_eq!(tools[1].description, "");
    assert_eq!(tools[1].input_schema, json!({"type": "object"}));

    let requests = script.requests();
    assert_eq!(requests[1]["method"], "tools/list");
    assert_eq!(requests[1]["id"], 2);
}

/// tools/call 解码全部内容块并保留 isError。
#[tokio::test]
async fn call_tool_returns_content_blocks_and_is_error() {
    let script = Arc::new(ScriptTransport::new(vec![
        response(1, json!({})),
        response(
            2,
            json!({
                "content": [
                    {"type": "text", "text": "line one"},
                    {"type": "image", "data": "AAAA"},
                    {"type": "text", "text": "line two"}
                ],
                "isError": true
            }),
        ),
    ]));
    let client = client_with(&script).await;
    let result = client
        .call_tool("echo", json!({"q": 1}))
        .await
        .expect("call");

    assert!(result.is_error);
    assert_eq!(result.content.len(), 3);
    assert_eq!(result.content[0].kind, "text");
    assert_eq!(result.content[0].text.as_deref(), Some("line one"));
    assert_eq!(result.content[1].kind, "image");
    assert_eq!(result.content[1].text, None);
    assert_eq!(result.content[2].text.as_deref(), Some("line two"));
}

/// tools/call 原样发送上游工具名与参数。
#[tokio::test]
async fn call_tool_sends_upstream_name_and_arguments_verbatim() {
    let script = Arc::new(ScriptTransport::new(vec![
        response(1, json!({})),
        response(2, json!({"content": [{"type": "text", "text": "ok"}]})),
    ]));
    let client = client_with(&script).await;
    let result = client
        .call_tool("greet", json!({"name": "ada", "count": 3}))
        .await
        .expect("call");
    assert!(!result.is_error);

    let requests = script.requests();
    assert_eq!(requests[1]["method"], "tools/call");
    assert_eq!(requests[1]["params"]["name"], "greet");
    assert_eq!(
        requests[1]["params"]["arguments"],
        json!({"name": "ada", "count": 3})
    );
}

/// JSON-RPC error 对象转成 McpError::Rpc 并保留码与消息。
#[tokio::test]
async fn rpc_error_response_becomes_mcp_error_rpc() {
    let script = Arc::new(ScriptTransport::new(vec![
        response(1, json!({})),
        rpc_error(2, -32601, "method not found"),
    ]));
    let client = client_with(&script).await;
    let error = client.list_tools().await.expect_err("rpc error");
    match error {
        McpError::Rpc { code, message } => {
            assert_eq!(code, -32601);
            assert_eq!(message, "method not found");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

/// 读响应会跳过通知，流结束返回 Closed。
#[tokio::test]
async fn read_response_skips_notifications_and_reports_eof() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(br#"{"jsonrpc":"2.0","method":"notifications/progress","params":{}}"#);
    bytes.push(b'\n');
    bytes.extend_from_slice(br#"{"jsonrpc":"2.0","id":7,"result":{"ok":true}}"#);
    bytes.push(b'\n');

    let mut reader = tokio::io::BufReader::new(&bytes[..]);
    let found = read_response_for(&mut reader, 7).await.expect("response");
    assert_eq!(found["result"]["ok"], true);

    let mut empty = tokio::io::BufReader::new(&b""[..]);
    let error = read_response_for(&mut empty, 1).await.expect_err("eof");
    assert!(matches!(error, McpError::Closed));
}

/// 工具名清洗非法字符后合法且稳定，并去掉非 ASCII。
/// 工具名清洗非法字符后合法且稳定，并去掉非 ASCII。
#[test]
fn tool_name_sanitizes_and_is_stable() {
    let name = tool_name("my server", "do/it");
    assert_eq!(name, "mcp__my_server__do_it");
    assert!(valid_tool_name(&name));
    assert_eq!(name, tool_name("my server", "do/it"));

    let unicode = tool_name("héllo", "wörk");
    assert!(valid_tool_name(&unicode));
    assert!(!unicode.contains('é'));
}

/// 超长工具名按注册表上限截断且仍合法。
#[test]
fn tool_name_truncates_to_registry_limit() {
    let name = tool_name(&"s".repeat(80), &"t".repeat(80));
    assert_eq!(name.len(), MAX_TOOL_NAME_LEN);
    assert!(valid_tool_name(&name));
    assert!(name.starts_with("mcp__"));
}

/// adapter 暴露清洗后的名字、截断后的描述与原始 schema。
#[tokio::test]
async fn adapter_exposes_metadata() {
    let script = Arc::new(ScriptTransport::new(vec![response(1, json!({}))]));
    let client = client_with(&script).await;
    let schema = json!({"type": "object", "properties": {"path": {"type": "string"}}});
    let tool = McpTool {
        name: "read file".into(),
        description: "d".repeat(MAX_DESCRIPTION_CHARS + 5),
        input_schema: schema.clone(),
    };
    let adapter = McpToolAdapter::new(client, &tool);

    assert_eq!(adapter.name(), tool_name("srv", "read file"));
    assert!(valid_tool_name(adapter.name()));
    assert_eq!(adapter.description().chars().count(), MAX_DESCRIPTION_CHARS);
    assert_eq!(adapter.schema(), schema);
    assert!(adapter.parallel_safe());
}

/// adapter 只拼接 text 块，并保留 isError。
#[tokio::test]
async fn adapter_joins_text_content_and_reports_tool_errors() {
    let script = Arc::new(ScriptTransport::new(vec![
        response(1, json!({})),
        response(
            2,
            json!({
                "content": [
                    {"type": "text", "text": "first"},
                    {"type": "image", "data": "AAAA"},
                    {"type": "text", "text": "second"}
                ],
                "isError": true
            }),
        ),
    ]));
    let client = client_with(&script).await;
    let adapter = McpToolAdapter::new(client, &sample_tool("boom", "Boom"));
    let outcome = adapter
        .call(json!({"a": 1}), &ToolContext::new("."))
        .await
        .expect("call");

    assert!(outcome.is_error);
    assert_eq!(outcome.content, "first\nsecond");
}

/// adapter 把 RPC 错误转成模型可见的错误结果。
#[tokio::test]
async fn adapter_maps_rpc_error_to_visible_outcome() {
    let script = Arc::new(ScriptTransport::new(vec![
        response(1, json!({})),
        rpc_error(2, -32000, "tool exploded"),
    ]));
    let client = client_with(&script).await;
    let adapter = McpToolAdapter::new(client, &sample_tool("boom", "Boom"));
    let outcome = adapter
        .call(json!({}), &ToolContext::new("."))
        .await
        .expect("call");

    assert!(outcome.is_error);
    assert_eq!(outcome.content, "mcp rpc error -32000: tool exploded");
}

/// adapter 把传输层失败转成 ToolError::Io。
#[tokio::test]
async fn adapter_maps_transport_failure_to_tool_io_error() {
    let script = Arc::new(ScriptTransport::new(vec![response(1, json!({}))]));
    let client = client_with(&script).await;
    script.closed.store(true, Ordering::Relaxed);
    let adapter = McpToolAdapter::new(client, &sample_tool("boom", "Boom"));
    let error = adapter
        .call(json!({}), &ToolContext::new("."))
        .await
        .expect_err("transport error");
    match error {
        ToolError::Io(message) => {
            assert!(message.contains("mcp tool call failed"), "{message}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

/// 配置解析读出 servers 的 args 与 env，空配置也合法。
#[test]
fn settings_parse_reads_servers_args_and_env() {
    let text = r#"
[[servers]]
name = "files"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem"]

[servers.env]
ROOT = "/tmp"

[[servers]]
name = "bare"
command = "echo"
"#;
    let settings = McpSettings::parse(text).expect("parse settings");

    assert_eq!(settings.servers.len(), 2);
    let files = &settings.servers[0];
    assert_eq!(files.name, "files");
    assert_eq!(files.command, "npx");
    assert_eq!(
        files.args,
        vec![
            "-y".to_string(),
            "@modelcontextprotocol/server-filesystem".to_string()
        ]
    );
    assert_eq!(files.env.get("ROOT").map(String::as_str), Some("/tmp"));
    let bare = &settings.servers[1];
    assert_eq!(bare.name, "bare");
    assert!(bare.args.is_empty());
    assert!(bare.env.is_empty());

    assert!(McpSettings::parse("")
        .expect("empty settings")
        .servers
        .is_empty());
}

/// 配置解析拒绝未知的 server 字段与根字段。
#[test]
fn settings_parse_rejects_unknown_fields() {
    let unknown_server_field = r#"
[[servers]]
name = "files"
command = "npx"
bogus = true
"#;
    let error = McpSettings::parse(unknown_server_field).expect_err("unknown field");
    assert!(matches!(error, McpError::Config(_)));

    let unknown_root_field = r#"
timeout = 5
[[servers]]
name = "files"
command = "npx"
"#;
    let error = McpSettings::parse(unknown_root_field).expect_err("unknown root field");
    assert!(matches!(error, McpError::Config(_)));
}

/// startup 缺省为 Warn，显式 warn/fail 能正确映射。
#[test]
fn settings_parse_reads_the_startup_policy() {
    let failing = McpSettings::parse(r#"startup = "fail""#).expect("parse startup");
    assert_eq!(failing.startup.as_deref(), Some("fail"));
    assert_eq!(failing.startup_policy(), McpStartupPolicy::Fail);

    let warning = McpSettings::parse(r#"startup = "warn""#).expect("parse startup");
    assert_eq!(warning.startup_policy(), McpStartupPolicy::Warn);

    let missing = McpSettings::parse("").expect("empty settings");
    assert_eq!(missing.startup, None);
    assert_eq!(missing.startup_policy(), McpStartupPolicy::Warn);
}

/// 未知的 startup 取值在解析期报配置错误。
#[test]
fn settings_parse_rejects_an_unknown_startup_policy() {
    let error = McpSettings::parse(r#"startup = "yolo""#).expect_err("bad startup policy");
    match error {
        McpError::Config(message) => {
            assert!(message.contains("startup"), "{message}");
            assert!(message.contains("yolo"), "{message}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

/// 启动失败的 server 被跳过，其余的照常注册。
#[tokio::test]
async fn connect_all_skips_a_failing_server_and_registers_the_rest() {
    let settings = McpSettings {
        startup: None,
        servers: vec![
            McpServerConfig {
                name: "broken".into(),
                command: "missing-binary".into(),
                args: Vec::new(),
                env: BTreeMap::new(),
            },
            McpServerConfig {
                name: "good".into(),
                command: "script".into(),
                args: vec!["--flag".into()],
                env: BTreeMap::new(),
            },
        ],
    };
    let script = Arc::new(ScriptTransport::new(vec![
        response(1, json!({})),
        response(
            2,
            json!({"tools": [
                {"name": "greet", "description": "Say hi", "inputSchema": {"type": "object"}}
            ]}),
        ),
    ]));
    let launched = Arc::clone(&script);
    let mut registry = Registry::new();
    let names = connect_all_with(&settings, &mut registry, move |config| {
        if config.name == "broken" {
            Err(McpError::Spawn {
                command: config.command.clone(),
                message: "not found".into(),
            })
        } else {
            Ok(Arc::clone(&launched) as Arc<dyn McpTransport>)
        }
    })
    .await
    .expect("connect");

    assert_eq!(names, vec!["mcp__good__greet".to_string()]);
    assert_eq!(registry.names(), vec!["mcp__good__greet"]);
    assert_eq!(registry.len(), 1);
    let tool = registry.get("mcp__good__greet").expect("registered tool");
    assert_eq!(tool.description(), "Say hi");

    let requests = script.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["method"], "initialize");
    assert_eq!(requests[1]["method"], "tools/list");
}

/// 各错误变体的展示文本保持可读且稳定。
#[test]
fn error_messages_are_readable() {
    assert_eq!(
        McpError::Timeout.to_string(),
        "timed out waiting for the mcp server"
    );
    assert_eq!(
        McpError::Closed.to_string(),
        "mcp server closed the transport"
    );
    assert_eq!(
        McpError::Config("bad toml".into()).to_string(),
        "config error: bad toml"
    );
    assert_eq!(
        McpError::Rpc {
            code: -1,
            message: "nope".into()
        }
        .to_string(),
        "rpc error -1: nope"
    );
    assert_eq!(
        McpError::Spawn {
            command: "x".into(),
            message: "missing".into()
        }
        .to_string(),
        "failed to spawn x: missing"
    );
}

/// stdio 传输层对真实子进程的端到端检查。
///
/// 默认 `#[ignore]`，因为它依赖 Windows PowerShell 的安装。
#[tokio::test]
#[ignore = "spawns a real child process; Windows PowerShell must be on PATH"]
async fn stdio_transport_roundtrips_with_a_real_process() {
    let config = McpServerConfig {
        name: "echo".into(),
        command: "powershell".into(),
        args: vec![
            "-NoProfile".into(),
            "-Command".into(),
            "$null = [Console]::In.ReadLine(); Write-Output '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}'"
                .into(),
        ],
        env: BTreeMap::new(),
    };
    let transport = StdioTransport::spawn(&config).expect("spawn");
    let answered = transport
        .roundtrip(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .await
        .expect("roundtrip");
    assert_eq!(answered["result"]["ok"], true);
}
