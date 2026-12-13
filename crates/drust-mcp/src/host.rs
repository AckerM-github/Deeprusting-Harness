//! Lifecycle host for MCP servers: spawn, handshake, status and restart.
//!
//! [`connect_all`](crate::connect_all) performs one fire-and-forget handshake
//! pass at startup. [`McpHost`] keeps each server's process, client and tool
//! list behind a shared handle, records failures together with the tail of the
//! server's stderr, and can restart one server without rebuilding the host.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use drust_tools::{Registry, Tool};
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::client::McpClient;
use crate::error::McpError;
use crate::protocol::McpTool;
use crate::tool::McpToolAdapter;
use crate::transport::{McpTransport, StdioTransport};
use crate::{McpServerConfig, McpSettings};

/// How long a freshly spawned server has to answer `initialize`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a handshaken server has to answer `tools/list`.
const TOOL_LIST_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the stderr reader task gets to drain the pipe after a failure.
const STDERR_SETTLE: Duration = Duration::from_millis(100);

/// What [`McpHost::start`] does when one server fails to come up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpStartupPolicy {
    /// Record and log the failure, then keep starting the remaining servers.
    Warn,
    /// Record and log the failure, then stop starting the remaining servers.
    Fail,
}

/// Lifecycle state of one configured server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerState {
    /// The host is spawning and handshaking the server.
    Starting,
    /// The handshake and tool listing succeeded.
    Ready,
    /// The server could not be brought up; the reason and stderr tail are kept.
    Failed {
        /// Human-readable cause of the failure.
        reason: String,
        /// Most recent stderr output of the process, up to 8 KiB.
        stderr_tail: String,
    },
}

/// Snapshot of one server, as shown by the CLI and the desktop UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerStatus {
    /// Configured server name.
    pub name: String,
    /// Current lifecycle state.
    pub state: ServerState,
    /// Number of tools the last successful listing returned.
    pub tool_count: usize,
    /// UTC epoch seconds of the most recent start attempt.
    pub started_at: i64,
    /// UTC epoch seconds of the most recent failure, if it failed.
    pub last_error_at: Option<i64>,
}

/// Everything one live server needs to stay reachable.
struct Entry {
    config: McpServerConfig,
    state: ServerState,
    client: Option<Arc<McpClient>>,
    tools: Vec<McpTool>,
    started_at: i64,
    last_error_at: Option<i64>,
}

impl Entry {
    fn ready(
        config: McpServerConfig,
        client: Arc<McpClient>,
        tools: Vec<McpTool>,
        started_at: i64,
    ) -> Self {
        Self {
            config,
            state: ServerState::Ready,
            client: Some(client),
            tools,
            started_at,
            last_error_at: None,
        }
    }

    fn failed(
        config: McpServerConfig,
        reason: String,
        stderr_tail: String,
        started_at: i64,
        error_at: i64,
    ) -> Self {
        Self {
            config,
            state: ServerState::Failed {
                reason,
                stderr_tail,
            },
            client: None,
            tools: Vec::new(),
            started_at,
            last_error_at: Some(error_at),
        }
    }

    fn status(&self) -> McpServerStatus {
        McpServerStatus {
            name: self.config.name.clone(),
            state: self.state.clone(),
            tool_count: self.tools.len(),
            started_at: self.started_at,
            last_error_at: self.last_error_at,
        }
    }
}

/// Creates the transport of one server. The production implementation spawns a
/// stdio child process; tests substitute scripted transports.
pub(crate) trait TransportLauncher: Send + Sync {
    /// Try to launch a transport for `config`.
    fn launch(&self, config: &McpServerConfig) -> Result<Arc<dyn McpTransport>, McpError>;
}

impl<F> TransportLauncher for F
where
    F: Fn(&McpServerConfig) -> Result<Arc<dyn McpTransport>, McpError> + Send + Sync,
{
    fn launch(&self, config: &McpServerConfig) -> Result<Arc<dyn McpTransport>, McpError> {
        self(config)
    }
}

/// The real launcher: every server is a stdio child process.
fn stdio_launcher() -> Arc<dyn TransportLauncher> {
    Arc::new(|config: &McpServerConfig| {
        Ok(Arc::new(StdioTransport::spawn(config)?) as Arc<dyn McpTransport>)
    })
}

/// One connect attempt: the status entry plus the error that caused it to fail.
struct Attempt {
    entry: Entry,
    error: Option<McpError>,
}

/// The shared host that owns every MCP server process.
///
/// The host is `Send + Sync` and cheap to share through an `Arc`. Async methods
/// never hold the entry lock across an await: they snapshot what they need,
/// release the lock and then talk to the server.
pub struct McpHost {
    entries: RwLock<BTreeMap<String, Entry>>,
    /// Serializes mutations so two `restart`s cannot race for one server.
    operations: Mutex<()>,
    launcher: Arc<dyn TransportLauncher>,
}

impl McpHost {
    /// Start every server in `settings` and return a host that owns them.
    ///
    /// A server that fails to spawn, handshake or list tools never panics the
    /// host: its [`ServerState::Failed`] status carries the reason and the tail
    /// of the child's stderr. [`McpStartupPolicy::Warn`] starts every server;
    /// [`McpStartupPolicy::Fail`] stops starting the remaining servers after the
    /// first failure and returns the host with the failure recorded.
    pub async fn start(settings: &McpSettings, startup: McpStartupPolicy) -> McpHost {
        Self::start_with(settings, startup, stdio_launcher()).await
    }

    /// [`McpHost::start`] with an injectable launcher, so tests can script
    /// transports.
    pub(crate) async fn start_with(
        settings: &McpSettings,
        startup: McpStartupPolicy,
        launcher: Arc<dyn TransportLauncher>,
    ) -> McpHost {
        let host = Self {
            entries: RwLock::new(BTreeMap::new()),
            operations: Mutex::new(()),
            launcher,
        };
        for config in &settings.servers {
            let Attempt { entry, .. } = host.connect(config.clone()).await;
            let failure = match &entry.state {
                ServerState::Failed { reason, .. } => Some(reason.clone()),
                ServerState::Starting | ServerState::Ready => None,
            };
            {
                let mut entries = host.write_entries();
                if entries.insert(config.name.clone(), entry).is_some() {
                    tracing::warn!(
                        server = %config.name,
                        "duplicate mcp server name; the last definition wins"
                    );
                }
            }
            if let Some(reason) = failure {
                if startup == McpStartupPolicy::Fail {
                    tracing::error!(
                        server = %config.name,
                        reason = %reason,
                        "mcp server failed to start; skipping the remaining servers"
                    );
                    return host;
                }
                tracing::warn!(server = %config.name, reason = %reason, "mcp server failed to start");
            }
        }
        host
    }

    /// Connect one more server and keep it alive under `config.name`.
    ///
    /// The server is recorded as [`ServerState::Failed`] and the connect error
    /// is returned when it does not come up. Adding a name that already exists
    /// is rejected and leaves the existing server untouched.
    pub async fn add(&self, config: McpServerConfig) -> Result<(), McpError> {
        let _guard = self.operations.lock().await;
        {
            let entries = self.read_entries();
            if entries.contains_key(&config.name) {
                return Err(McpError::Config(format!(
                    "mcp server `{}` already exists",
                    config.name
                )));
            }
        }
        let name = config.name.clone();
        let Attempt { entry, error } = self.connect(config).await;
        self.write_entries().insert(name, entry);
        match error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Stop `name` and forget it. Its tools disappear from the next
    /// [`McpHost::register_tools`] pass.
    pub async fn remove(&self, name: &str) -> Result<(), McpError> {
        let _guard = self.operations.lock().await;
        let removed = self.write_entries().remove(name);
        match removed {
            Some(_) => Ok(()),
            None => Err(unknown_server(name)),
        }
    }

    /// Stop `name` and start it again from its stored configuration.
    ///
    /// The old process is dropped before the replacement is spawned. A
    /// successful restart moves the server back to [`ServerState::Ready`] with
    /// a fresh tool count; a failed one records [`ServerState::Failed`] with the
    /// new stderr tail and returns the connect error.
    pub async fn restart(&self, name: &str) -> Result<(), McpError> {
        let _guard = self.operations.lock().await;
        let config = match self.read_entries().get(name) {
            Some(entry) => entry.config.clone(),
            None => return Err(unknown_server(name)),
        };
        // Drop the previous process (and its client) before spawning the
        // replacement, so a failed restart never leaves two children behind.
        {
            let mut entries = self.write_entries();
            entries.remove(name);
        }
        let Attempt { entry, error } = self.connect(config).await;
        self.write_entries().insert(name.to_string(), entry);
        match error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Snapshot every server, sorted by name.
    pub fn status(&self) -> Vec<McpServerStatus> {
        self.read_entries().values().map(Entry::status).collect()
    }

    /// Register the cached tools of every ready server as [`McpToolAdapter`]s.
    ///
    /// This keeps the [`connect_all`](crate::connect_all) semantics: servers
    /// that are not ready are skipped, tools are named
    /// `mcp__<server>__<tool>`, and names the registry rejects are logged and
    /// left out. The tool lists were captured at connect time, so this never
    /// talks to a server and never fails.
    pub async fn register_tools(&self, registry: &mut Registry) -> Result<Vec<String>, McpError> {
        let ready: Vec<(Arc<McpClient>, Vec<McpTool>)> = {
            let entries = self.read_entries();
            entries
                .values()
                .filter_map(|entry| {
                    entry
                        .client
                        .as_ref()
                        .map(|client| (Arc::clone(client), entry.tools.clone()))
                })
                .collect()
        };
        let mut registered = Vec::new();
        for (client, tools) in ready {
            for tool in tools {
                let adapter = McpToolAdapter::new(Arc::clone(&client), &tool);
                let name = adapter.name().to_string();
                match registry.register(Arc::new(adapter)) {
                    Ok(()) => registered.push(name),
                    Err(error) => tracing::warn!(
                        server = client.server(),
                        tool = %name,
                        error = %error,
                        "skipping mcp tool the registry rejected"
                    ),
                }
            }
        }
        Ok(registered)
    }

    /// One spawn + handshake + tools/list attempt. Never panics; failures are
    /// carried in both the returned entry and the returned error.
    async fn connect(&self, config: McpServerConfig) -> Attempt {
        let started_at = now_epoch_secs();
        let transport = match self.launcher.launch(&config) {
            Ok(transport) => transport,
            Err(error) => {
                let reason = format!("spawn failed: {error}");
                return Attempt {
                    entry: Entry::failed(
                        config,
                        reason,
                        String::new(),
                        started_at,
                        now_epoch_secs(),
                    ),
                    error: Some(error),
                };
            }
        };
        let client = match timeout(
            HANDSHAKE_TIMEOUT,
            McpClient::start(config.name.clone(), Arc::clone(&transport)),
        )
        .await
        {
            Ok(Ok(client)) => client,
            Ok(Err(error)) => {
                let reason = format!("handshake failed: {error}");
                let entry = failed_entry(config, transport, reason, started_at).await;
                return Attempt {
                    entry,
                    error: Some(error),
                };
            }
            Err(_) => {
                let reason = format!("handshake timed out after {}s", HANDSHAKE_TIMEOUT.as_secs());
                let entry = failed_entry(config, transport, reason, started_at).await;
                return Attempt {
                    entry,
                    error: Some(McpError::Timeout),
                };
            }
        };
        let tools = match timeout(TOOL_LIST_TIMEOUT, client.list_tools()).await {
            Ok(Ok(tools)) => tools,
            Ok(Err(error)) => {
                let reason = format!("tools/list failed: {error}");
                drop(client);
                let entry = failed_entry(config, transport, reason, started_at).await;
                return Attempt {
                    entry,
                    error: Some(error),
                };
            }
            Err(_) => {
                let reason = format!(
                    "tools/list timed out after {}s",
                    TOOL_LIST_TIMEOUT.as_secs()
                );
                drop(client);
                let entry = failed_entry(config, transport, reason, started_at).await;
                return Attempt {
                    entry,
                    error: Some(McpError::Timeout),
                };
            }
        };
        Attempt {
            entry: Entry::ready(config, client, tools, started_at),
            error: None,
        }
    }

    fn read_entries(&self) -> RwLockReadGuard<'_, BTreeMap<String, Entry>> {
        self.entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_entries(&self) -> RwLockWriteGuard<'_, BTreeMap<String, Entry>> {
        self.entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Build a failed entry, giving the stderr drain task a moment to finish first.
async fn failed_entry(
    config: McpServerConfig,
    transport: Arc<dyn McpTransport>,
    reason: String,
    started_at: i64,
) -> Entry {
    tokio::time::sleep(STDERR_SETTLE).await;
    let stderr_tail = transport.stderr_tail();
    Entry::failed(config, reason, stderr_tail, started_at, now_epoch_secs())
}

/// UTC epoch seconds, without pulling in a date/time crate.
fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

fn unknown_server(name: &str) -> McpError {
    McpError::Config(format!("unknown mcp server `{name}`"))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use drust_tools::Registry;
    use serde_json::{json, Value};

    use super::*;
    use crate::transport::{StderrTail, STDERR_TAIL_LIMIT};

    /// An in-memory server that answers the protocol from a canned script.
    struct MockTransport {
        handshake_error: Option<String>,
        tools: Vec<Value>,
        stderr: String,
    }

    impl MockTransport {
        fn ready(tool_names: &[&str]) -> Arc<Self> {
            Arc::new(Self {
                handshake_error: None,
                tools: tool_names
                    .iter()
                    .map(|name| {
                        json!({
                            "name": name,
                            "description": format!("{name} tool"),
                            "inputSchema": {"type": "object"},
                        })
                    })
                    .collect(),
                stderr: String::new(),
            })
        }

        fn failing(stderr: &str) -> Arc<Self> {
            Arc::new(Self {
                handshake_error: Some("initialize rejected".into()),
                tools: Vec::new(),
                stderr: stderr.into(),
            })
        }
    }

    #[async_trait]
    impl McpTransport for MockTransport {
        async fn roundtrip(&self, request: Value) -> Result<Value, McpError> {
            let id = request.get("id").and_then(Value::as_u64).unwrap_or(0);
            let method = request
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match method {
                "initialize" => match &self.handshake_error {
                    Some(message) => Err(McpError::Rpc {
                        code: -32000,
                        message: message.clone(),
                    }),
                    None => Ok(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {"protocolVersion": "2024-11-05"},
                    })),
                },
                "tools/list" => Ok(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"tools": self.tools},
                })),
                other => Err(McpError::Protocol(format!("unexpected method {other}"))),
            }
        }

        async fn send(&self, _notification: Value) -> Result<(), McpError> {
            Ok(())
        }

        fn stderr_tail(&self) -> String {
            self.stderr.clone()
        }
    }

    /// A launcher that hands out `transports` in order, one per connect attempt.
    fn scripted_launcher(transports: Vec<Arc<MockTransport>>) -> Arc<dyn TransportLauncher> {
        let queue = Arc::new(Mutex::new(VecDeque::from(transports)));
        Arc::new(
            move |_config: &McpServerConfig| -> Result<Arc<dyn McpTransport>, McpError> {
                let transport = queue
                    .lock()
                    .expect("launcher queue poisoned")
                    .pop_front()
                    .ok_or_else(|| McpError::Config("no scripted transport left".into()))?;
                Ok(transport)
            },
        )
    }

    fn config(name: &str) -> McpServerConfig {
        McpServerConfig {
            name: name.into(),
            command: "mock-mcp".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        }
    }

    fn settings(names: &[&str]) -> McpSettings {
        McpSettings {
            startup: None,
            servers: names.iter().map(|name| config(name)).collect(),
        }
    }

    #[tokio::test]
    async fn handshake_failure_records_failed_state_with_stderr_tail() {
        let host = McpHost::start_with(
            &settings(&["crashy"]),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![MockTransport::failing("fatal: bad config\n")]),
        )
        .await;

        let status = host.status();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].name, "crashy");
        assert_eq!(status[0].tool_count, 0);
        assert!(status[0].started_at > 0);
        assert!(status[0].last_error_at.unwrap_or(0) > 0);
        match &status[0].state {
            ServerState::Failed {
                reason,
                stderr_tail,
            } => {
                assert!(reason.contains("handshake"), "reason: {reason}");
                assert!(
                    stderr_tail.contains("fatal: bad config"),
                    "stderr tail: {stderr_tail:?}"
                );
            }
            other => panic!("expected a failed server, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn restart_recovers_a_failed_server() {
        let host = McpHost::start_with(
            &settings(&["flaky"]),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![
                MockTransport::failing("crashed during initialize"),
                MockTransport::ready(&["ping", "pong"]),
            ]),
        )
        .await;
        assert!(matches!(
            &host.status()[0].state,
            ServerState::Failed { .. }
        ));

        host.restart("flaky").await.expect("restart");

        let status = host.status();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].name, "flaky");
        assert_eq!(status[0].state, ServerState::Ready);
        assert_eq!(status[0].tool_count, 2);
        assert!(status[0].started_at > 0);
        assert_eq!(status[0].last_error_at, None);
    }

    #[tokio::test]
    async fn status_is_sorted_by_name_and_reports_start_times() {
        let host = McpHost::start_with(
            &settings(&["zeta", "alpha", "beta"]),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![
                MockTransport::ready(&["z"]),
                MockTransport::ready(&["a"]),
                MockTransport::ready(&["b"]),
            ]),
        )
        .await;

        let status = host.status();
        let names: Vec<&str> = status.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "beta", "zeta"]);
        for entry in &status {
            assert_eq!(entry.state, ServerState::Ready);
            assert!(entry.started_at > 0);
            assert_eq!(entry.tool_count, 1);
        }
    }

    #[tokio::test]
    async fn register_tools_skips_failed_servers_and_registers_ready_ones() {
        let host = McpHost::start_with(
            &settings(&["broken", "good"]),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![
                MockTransport::failing("no such command"),
                MockTransport::ready(&["greet"]),
            ]),
        )
        .await;

        let mut registry = Registry::new();
        let registered = host.register_tools(&mut registry).await.expect("register");
        assert_eq!(registered, vec!["mcp__good__greet".to_string()]);
        assert_eq!(registry.names(), vec!["mcp__good__greet"]);
        assert_eq!(
            registry
                .get("mcp__good__greet")
                .expect("registered tool")
                .description(),
            "greet tool"
        );
    }

    #[tokio::test]
    async fn unknown_server_restart_and_remove_report_errors() {
        let host = McpHost::start_with(
            &McpSettings::default(),
            McpStartupPolicy::Warn,
            scripted_launcher(Vec::new()),
        )
        .await;

        let restart_error = host.restart("ghost").await.expect_err("unknown restart");
        assert!(
            restart_error.to_string().contains("unknown mcp server"),
            "{restart_error}"
        );
        let remove_error = host.remove("ghost").await.expect_err("unknown remove");
        assert!(
            remove_error.to_string().contains("unknown mcp server"),
            "{remove_error}"
        );
    }

    #[tokio::test]
    async fn add_and_remove_update_status() {
        let host = McpHost::start_with(
            &McpSettings::default(),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![MockTransport::ready(&["late"])]),
        )
        .await;
        assert!(host.status().is_empty());

        host.add(config("late")).await.expect("add");
        let status = host.status();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].state, ServerState::Ready);
        assert_eq!(status[0].tool_count, 1);

        let duplicate = host.add(config("late")).await.expect_err("duplicate add");
        assert!(
            duplicate.to_string().contains("already exists"),
            "{duplicate}"
        );
        assert_eq!(host.status().len(), 1);

        host.remove("late").await.expect("remove");
        assert!(host.status().is_empty());
    }

    #[tokio::test]
    async fn fail_policy_stops_after_the_first_failure_but_returns_a_host() {
        let host = McpHost::start_with(
            &settings(&["broken", "later"]),
            McpStartupPolicy::Fail,
            scripted_launcher(vec![
                MockTransport::failing("nope"),
                MockTransport::ready(&["x"]),
            ]),
        )
        .await;

        let status = host.status();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].name, "broken");
        assert!(matches!(&status[0].state, ServerState::Failed { .. }));
    }

    #[test]
    fn stderr_tail_keeps_only_the_most_recent_bytes() {
        let mut tail = StderrTail::default();
        tail.push(&vec![b'a'; STDERR_TAIL_LIMIT * 2]);
        let text = tail.text();
        assert_eq!(text.len(), STDERR_TAIL_LIMIT);
        assert!(text.bytes().all(|byte| byte == b'a'));

        tail.push(b"the-end");
        let text = tail.text();
        assert_eq!(text.len(), STDERR_TAIL_LIMIT);
        assert!(text.ends_with("the-end"), "{text}");

        let mut lossy = StderrTail::default();
        lossy.push(&[0xff, 0xfe]);
        assert!(!lossy.text().is_empty());
    }

    #[test]
    fn host_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<McpHost>();
        assert_send_sync::<McpServerStatus>();
        assert_send_sync::<ServerState>();
    }

    /// End-to-end check: the default launcher captures a real child's stderr.
    #[cfg(windows)]
    #[tokio::test]
    async fn start_captures_stderr_from_a_real_child_process() {
        let settings = McpSettings {
            startup: None,
            servers: vec![McpServerConfig {
                name: "noisy".into(),
                command: "cmd".into(),
                args: vec![
                    "/C".into(),
                    "echo host-stderr-marker 1>&2 & exit /b 1".into(),
                ],
                env: BTreeMap::new(),
            }],
        };
        let host = McpHost::start(&settings, McpStartupPolicy::Warn).await;
        let status = host.status();
        assert_eq!(status.len(), 1);
        match &status[0].state {
            ServerState::Failed { stderr_tail, .. } => {
                assert!(
                    stderr_tail.contains("host-stderr-marker"),
                    "stderr tail: {stderr_tail:?}"
                );
            }
            other => panic!("expected a failed server, got {other:?}"),
        }
    }

    /// Unix counterpart of the real-child stderr check.
    #[cfg(unix)]
    #[tokio::test]
    async fn start_captures_stderr_from_a_real_child_process_unix() {
        let settings = McpSettings {
            startup: None,
            servers: vec![McpServerConfig {
                name: "noisy".into(),
                command: "sh".into(),
                args: vec!["-c".into(), "echo host-stderr-marker 1>&2; exit 1".into()],
                env: BTreeMap::new(),
            }],
        };
        let host = McpHost::start(&settings, McpStartupPolicy::Warn).await;
        let status = host.status();
        match &status[0].state {
            ServerState::Failed { stderr_tail, .. } => {
                assert!(
                    stderr_tail.contains("host-stderr-marker"),
                    "stderr tail: {stderr_tail:?}"
                );
            }
            other => panic!("expected a failed server, got {other:?}"),
        }
    }
}
