//! MCP server 的生命周期宿主：拉起进程、握手、状态快照与重启。
//!
//! [`connect_all`](crate::connect_all) 只在启动时做一次性握手；[`McpHost`] 则把每个
//! server 的进程、客户端与工具表放在共享句柄后面长期持有，失败时连同 stderr 尾部
//! 一起记录。并发约定：异步方法绝不跨 await 持有 entry 锁——先快照所需数据、释放
//! 锁，再与 server 通信；所有变更由 `operations` 互斥锁串行化。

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

/// 新拉起的 server 必须在多长时间内应答 `initialize`。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 握手成功的 server 必须在多长时间内应答 `tools/list`。
const TOOL_LIST_TIMEOUT: Duration = Duration::from_secs(5);

/// 失败后留给 stderr 读取任务排空管道的时间。
const STDERR_SETTLE: Duration = Duration::from_millis(100);

/// 单个 server 起不来时 [`McpHost::start`] 的行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpStartupPolicy {
    /// 记录并打日志后继续启动其余 server。
    Warn,
    /// 记录并打日志后停止启动其余 server。
    Fail,
}

/// 一个已配置 server 的生命周期状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerState {
    /// host 正在拉起并握手该 server。
    Starting,
    /// 握手与列工具都已成功。
    Ready,
    /// server 无法启动；保留原因与 stderr 尾部。
    Failed {
        /// 可读的失败原因。
        reason: String,
        /// 进程最近的 stderr 输出，最多 8 KiB。
        stderr_tail: String,
    },
}

/// 单个 server 的快照，供 CLI 与桌面 UI 展示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerStatus {
    /// 配置里的 server 名。
    pub name: String,
    /// 当前生命周期状态。
    pub state: ServerState,
    /// 最近一次成功列举返回的工具数。
    pub tool_count: usize,
    /// 最近一次启动尝试的 UTC 纪元秒。
    pub started_at: i64,
    /// 最近一次失败的 UTC 纪元秒；从未失败则为 `None`。
    pub last_error_at: Option<i64>,
}

/// 一个存活的 server 保持可访问所需的全部状态。
struct Entry {
    config: McpServerConfig,
    state: ServerState,
    client: Option<Arc<McpClient>>,
    tools: Vec<McpTool>,
    started_at: i64,
    last_error_at: Option<i64>,
}

impl Entry {
    /// 构造握手与列工具都成功的 entry。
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

    /// 构造失败 entry；`stderr_tail` 由调用方在排空管道后提供。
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

    /// 转成对外可见的状态快照。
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

/// 为一个 server 创建传输层。生产实现拉起 stdio 子进程，测试替换成脚本化传输。
pub(crate) trait TransportLauncher: Send + Sync {
    /// 尝试为 `config` 启动一个传输层。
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

/// 真正的启动器：每个 server 都是一个 stdio 子进程。
fn stdio_launcher() -> Arc<dyn TransportLauncher> {
    Arc::new(|config: &McpServerConfig| {
        Ok(Arc::new(StdioTransport::spawn(config)?) as Arc<dyn McpTransport>)
    })
}

/// 一次连接尝试：状态 entry，以及导致失败的原始错误（成功时为 `None`）。
struct Attempt {
    entry: Entry,
    error: Option<McpError>,
}

/// 拥有所有 MCP server 进程的共享宿主。
///
/// host 是 `Send + Sync` 的，放在 `Arc` 里共享代价很低。异步方法绝不跨 await
/// 持有 entry 锁：先快照所需数据、释放锁，再与 server 通信。
pub struct McpHost {
    entries: RwLock<BTreeMap<String, Entry>>,
    /// 串行化变更操作，避免两次 `restart` 争抢同一个 server。
    operations: Mutex<()>,
    launcher: Arc<dyn TransportLauncher>,
}

impl McpHost {
    /// 启动 `settings` 里的所有 server，返回拥有它们的 host。
    ///
    /// 启动、握手或列工具失败的 server 不会让 host panic：它的
    /// [`ServerState::Failed`] 状态会带上原因与子进程 stderr 尾部。
    /// [`McpStartupPolicy::Warn`] 会继续启动其余 server；
    /// [`McpStartupPolicy::Fail`] 在首个失败后停止启动剩余 server，但同样返回
    /// 记录了失败的 host。
    pub async fn start(settings: &McpSettings, startup: McpStartupPolicy) -> McpHost {
        Self::start_with(settings, startup, stdio_launcher()).await
    }

    /// 与 [`McpHost::start`] 相同，但可注入启动器，让测试用脚本化传输。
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

    /// 再连接一个 server，并以 `config.name` 长期持有它。
    ///
    /// 起不来时仍会在表里留下 [`ServerState::Failed`] 记录，同时返回连接错误；
    /// 名字已存在则直接拒绝，已有的 server 不受影响。
    ///
    /// # Errors
    ///
    /// 重名时返回 [`McpError::Config`]；启动/握手/列工具失败时返回导致失败的
    /// [`McpError`]，失败状态同时记入表里。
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

    /// 停止 `name` 并从表中忘记它；它的工具会从下一次
    /// [`McpHost::register_tools`] 中消失。
    ///
    /// # Errors
    ///
    /// 未知名字返回 [`McpError::Config`]。
    pub async fn remove(&self, name: &str) -> Result<(), McpError> {
        let _guard = self.operations.lock().await;
        let removed = self.write_entries().remove(name);
        match removed {
            Some(_) => Ok(()),
            None => Err(unknown_server(name)),
        }
    }

    /// 停止 `name`，再用它保存的配置重新启动。
    ///
    /// 先丢弃旧进程再拉起新进程。重启成功后 server 回到
    /// [`ServerState::Ready`] 并刷新工具数；失败则记录新的
    /// [`ServerState::Failed`]（含新 stderr 尾部）并返回连接错误。
    ///
    /// # Errors
    ///
    /// 未知名字返回 [`McpError::Config`]；重启时的启动/握手/列工具失败返回
    /// 导致失败的 [`McpError`]。
    pub async fn restart(&self, name: &str) -> Result<(), McpError> {
        let _guard = self.operations.lock().await;
        let config = match self.read_entries().get(name) {
            Some(entry) => entry.config.clone(),
            None => return Err(unknown_server(name)),
        };
        // 先丢弃旧进程（及其客户端）再拉起替代者，
        // 这样重启失败也不会留下两个子进程。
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

    /// 按名字排序快照所有 server。
    pub fn status(&self) -> Vec<McpServerStatus> {
        self.read_entries().values().map(Entry::status).collect()
    }

    /// 把每个就绪 server 缓存的工具注册成 [`McpToolAdapter`]。
    ///
    /// 语义与 [`connect_all`](crate::connect_all) 一致：未就绪的 server 跳过，
    /// 工具名形如 `mcp__<server>__<tool>`，注册表拒绝的名字记日志后略过。工具表
    /// 是连接时缓存下来的，因此这里既不会与 server 通信，也不会失败。
    ///
    /// # Errors
    ///
    /// 当前实现不会返回 `Err`：被注册表拒绝的工具记日志后略过。保留 `Result`
    /// 是为了与注册表 API 保持一致。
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

    /// 一次「spawn + 握手 + tools/list」尝试。不会 panic；失败同时体现在返回的
    /// entry 与 error 里。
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

    /// 取读锁；锁中毒时继续使用内部数据（中毒不影响数据一致性）。
    fn read_entries(&self) -> RwLockReadGuard<'_, BTreeMap<String, Entry>> {
        self.entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 取写锁；锁中毒时继续使用内部数据。
    fn write_entries(&self) -> RwLockWriteGuard<'_, BTreeMap<String, Entry>> {
        self.entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 构造失败 entry；先等一下让 stderr 读取任务把管道里剩余内容写完。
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

/// 当前 UTC 纪元秒，不为此引入日期时间库。
fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// 未知 server 名的统一错误。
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

    /// 用预置剧本应答协议的内存传输层，替代真实子进程。
    struct MockTransport {
        handshake_error: Option<String>,
        tools: Vec<Value>,
        stderr: String,
    }

    impl MockTransport {
        /// 握手成功、按 `tool_names` 列出工具的剧本。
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

        /// `initialize` 被拒、stderr 带指定内容的失败剧本。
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

    /// 按顺序发放 `transports` 的启动器，每次连接尝试取一个。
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

    /// 握手失败时记 Failed 状态，并保留 stderr 尾部与时间戳。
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

    /// restart 能把失败的 server 恢复成 Ready 并刷新工具数。
    /// restart 能把失败的 server 恢复成 Ready 并刷新工具数。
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

    /// status 按名字排序，并带上启动时间与工具数。
    /// status 按名字排序，并带上启动时间与工具数。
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

    /// register_tools 跳过失败 server，只注册就绪 server 的工具。
    /// register_tools 跳过失败 server，只注册就绪 server 的工具。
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

    /// restart/remove 未知 server 都返回配置错误。
    /// restart/remove 未知 server 都返回配置错误。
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

    /// add 拒绝重名、remove 后状态清空。
    /// add 拒绝重名、remove 后状态清空。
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

    /// Fail 策略在首个失败后停止，但仍返回 host 且失败可查。
    /// Fail 策略在首个失败后停止启动，但仍返回 host 且失败可查。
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

    /// StderrTail 只保留最近的字节，并正确处理非 UTF-8。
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

    /// host 与状态类型必须 Send + Sync，才能跨任务共享。
    #[test]
    fn host_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<McpHost>();
        assert_send_sync::<McpServerStatus>();
        assert_send_sync::<ServerState>();
    }

    /// 端到端检查：默认启动器能抓到真实子进程的 stderr。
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

    /// 真实子进程 stderr 检查的 Unix 版本。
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
