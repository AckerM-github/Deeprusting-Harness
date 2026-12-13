//! MCP server 的生命周期宿主：拉起进程、握手、状态快照与重启。
//!
//! [`connect_all`](crate::connect_all) 只在启动时做一次性握手；[`McpHost`] 则把每个
//! server 的进程、客户端与工具表放在共享句柄后面长期持有，失败时连同 stderr 尾部
//! 一起记录。并发约定：异步方法绝不跨 await 持有 entry 锁——先快照所需数据、释放
//! 锁，再与 server 通信；所有变更由 `operations` 互斥锁串行化。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex as StdMutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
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

/// 尚未被 take_transitions 取走的启动期状态上限；溢出时丢最旧的转换。
const MAX_PENDING_TRANSITIONS: usize = 64;

/// 单个 server 起不来时 [`McpHost::start`] 的行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpStartupPolicy {
    /// 记录并打日志后继续启动其余 server。
    Warn,
    /// 记录并打日志后停止实际启动其余 server；剩余 server 以 skipped 失败进表。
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

/// 一次 server 生命周期状态转换，host 用它向会话层产出 mcp.server 事件。
///
/// state 与 drust-session 的 McpServerData.state 取同样的字符串：
/// starting / ready / failed / stopped；detail 携带失败原因等附加信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateChange {
    /// 配置里的 server 名。
    pub server: String,
    /// 生命周期状态字符串。
    pub state: &'static str,
    /// 失败原因等附加信息；正常状态为 None。
    pub detail: Option<String>,
}

impl StateChange {
    /// 构造一次状态转换。
    fn new(server: impl Into<String>, state: &'static str, detail: Option<String>) -> Self {
        Self {
            server: server.into(),
            state,
            detail,
        }
    }
}

/// 状态变化回调。
///
/// host 每次状态转换后同步调用（不持有 entry 锁），供上层把 mcp.server 事件
/// 写进会话日志；回调应自行做同步入队，不要阻塞调用线程。
pub type StateListener = Arc<dyn Fn(StateChange) + Send + Sync>;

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
    /// 构造正在启动的 entry；connect 完成前它让并发 status() 看到中间态。
    fn starting(config: McpServerConfig, started_at: i64) -> Self {
        Self {
            config,
            state: ServerState::Starting,
            client: None,
            tools: Vec::new(),
            started_at,
            last_error_at: None,
        }
    }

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
    /// 串行化变更操作，避免两次 restart 争抢同一个 server。
    operations: Mutex<()>,
    launcher: Arc<dyn TransportLauncher>,
    /// 状态变化回调；None 时转换只留在 transitions 队列里。
    listener: RwLock<Option<StateListener>>,
    /// 尚未被 take_transitions 取走的状态转换（启动期补发用）。
    transitions: StdMutex<Vec<StateChange>>,
}

impl McpHost {
    /// 用给定启动器构造空 host。
    fn with_launcher(launcher: Arc<dyn TransportLauncher>) -> Self {
        Self {
            entries: RwLock::new(BTreeMap::new()),
            operations: Mutex::new(()),
            launcher,
            listener: RwLock::new(None),
            transitions: StdMutex::new(Vec::new()),
        }
    }

    /// 注册状态变化回调：之后每次状态转换都会同步调用它。
    ///
    /// 启动期（start 返回之前）产生的转换用 take_transitions 取走，之后的变化
    /// 才走回调；上层应在 start 之后先取一次 take_transitions 再安装回调。
    pub fn set_listener(&self, listener: StateListener) {
        *self
            .listener
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(listener);
    }

    /// 取走并清空尚未消费的状态转换。
    ///
    /// 上层启动时还没装回调，启动期间的 starting/ready/failed 只能靠这里补发。
    pub fn take_transitions(&self) -> Vec<StateChange> {
        let mut guard = self
            .transitions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *guard)
    }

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
        let host = Self::with_launcher(launcher);
        // 首个失败的名字；一旦设置，后续 server 只记录跳过，不再实际启动。
        let mut skipped_after: Option<String> = None;
        for config in &settings.servers {
            if let Some(first_failure) = &skipped_after {
                let now = now_epoch_secs();
                let reason =
                    format!("skipped: startup policy fail (first failure: {first_failure})");
                tracing::error!(
                    server = %config.name,
                    "mcp server not started because an earlier server failed under the fail policy"
                );
                host.store(Entry::failed(
                    config.clone(),
                    reason,
                    String::new(),
                    now,
                    now,
                ));
                continue;
            }
            host.begin_starting(config);
            let Attempt { entry, .. } = host.connect(config.clone()).await;
            let failure = match &entry.state {
                ServerState::Failed { reason, .. } => Some(reason.clone()),
                ServerState::Starting | ServerState::Ready => None,
            };
            host.store(entry);
            if let Some(reason) = failure {
                if startup == McpStartupPolicy::Fail {
                    tracing::error!(
                        server = %config.name,
                        reason = %reason,
                        "mcp server failed to start; skipping the remaining servers"
                    );
                    skipped_after = Some(config.name.clone());
                } else {
                    tracing::warn!(server = %config.name, reason = %reason, "mcp server failed to start");
                }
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
        self.begin_starting(&config);
        let Attempt { entry, error } = self.connect(config).await;
        self.store(entry);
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
            Some(entry) => {
                // 先放掉 entry 锁再丢弃进程（Drop 里会同步清理进程树），然后广播 stopped。
                drop(entry);
                self.emit(StateChange::new(name.to_string(), "stopped", None));
                Ok(())
            }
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
        let removed = self.write_entries().remove(name);
        if let Some(entry) = removed {
            drop(entry);
            self.emit(StateChange::new(name.to_string(), "stopped", None));
        }
        self.begin_starting(&config);
        let Attempt { entry, error } = self.connect(config).await;
        self.store(entry);
        match error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// 按名字排序快照所有 server。
    ///
    /// 快照前先探测每个 Ready server 的子进程是否还活着：进程已退出则把它纠正
    /// 为 Failed（带最近 stderr 尾部）并广播 failed 转换。
    pub fn status(&self) -> Vec<McpServerStatus> {
        self.refresh_liveness();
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
        // 注册前刷新存活：已退出的 server 不能把过期工具注进注册表。
        self.refresh_liveness();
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

    /// 记录一次正在启动，并入队/广播 starting。
    fn begin_starting(&self, config: &McpServerConfig) {
        let started_at = now_epoch_secs();
        self.store(Entry::starting(config.clone(), started_at));
    }

    /// 写入 entry，并广播它的状态。
    fn store(&self, entry: Entry) {
        let change = state_change(&entry);
        let name = entry.config.name.clone();
        {
            let mut entries = self.write_entries();
            if let Some(previous) = entries.insert(name, entry) {
                // 正常路径（begin_starting 再 store）覆盖的是自己刚插入的 Starting，
                // 只有配置里出现同名 server 时才是真正的后者覆盖前者。
                if !matches!(previous.state, ServerState::Starting) {
                    tracing::warn!(
                        server = %previous.config.name,
                        "duplicate mcp server name; the last definition wins"
                    );
                }
            }
        }
        self.emit(change);
    }

    /// 入队并广播一次状态转换。
    ///
    /// 必须在不持有 entry 锁时调用：监听器可能重入 host（例如立刻查状态）。
    fn emit(&self, change: StateChange) {
        let listener = {
            let mut queue = self
                .transitions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if queue.len() == MAX_PENDING_TRANSITIONS {
                queue.remove(0);
            }
            queue.push(change.clone());
            self.listener
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        };
        if let Some(listener) = listener {
            listener(change);
        }
    }

    /// 探测所有 Ready server 的子进程；已退出的纠正为 Failed 并广播。
    ///
    /// status() 与 register_tools() 之前必须做这一步，否则 MCP server 崩溃后
    /// host 会永远报告 Ready，并继续注入已经不可用的工具。
    fn refresh_liveness(&self) -> Vec<StateChange> {
        let mut changes = Vec::new();
        let mut dead_clients = Vec::new();
        {
            let mut entries = self.write_entries();
            for entry in entries.values_mut() {
                let Some(client) = entry.client.as_ref() else {
                    continue;
                };
                if client.is_alive() {
                    continue;
                }
                let stderr_tail = client.stderr_tail();
                tracing::warn!(
                    server = %entry.config.name,
                    "mcp server process exited unexpectedly; marking it failed"
                );
                entry.state = ServerState::Failed {
                    reason: "server process exited unexpectedly".into(),
                    stderr_tail,
                };
                entry.last_error_at = Some(now_epoch_secs());
                entry.tools.clear();
                if let Some(client) = entry.client.take() {
                    dead_clients.push(client);
                }
                changes.push(state_change(entry));
            }
        }
        // 客户端 Drop 会同步清理子进程树，放在 entry 锁外，避免边持锁边等进程退出。
        drop(dead_clients);
        for change in &changes {
            self.emit(change.clone());
        }
        changes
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

/// 把 entry 的当前状态映射成对外广播的状态转换。
fn state_change(entry: &Entry) -> StateChange {
    let (state, detail) = match &entry.state {
        ServerState::Starting => ("starting", None),
        ServerState::Ready => ("ready", None),
        ServerState::Failed { reason, .. } => ("failed", Some(reason.clone())),
    };
    StateChange::new(entry.config.name.clone(), state, detail)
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
    use std::sync::atomic::{AtomicBool, Ordering};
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
        /// 存活位；测试把它翻成 false 来模拟 server 进程退出。
        alive: Arc<AtomicBool>,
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
                alive: Arc::new(AtomicBool::new(true)),
            })
        }

        /// `initialize` 被拒、stderr 带指定内容的失败剧本。
        fn failing(stderr: &str) -> Arc<Self> {
            Arc::new(Self {
                handshake_error: Some("initialize rejected".into()),
                tools: Vec::new(),
                stderr: stderr.into(),
                alive: Arc::new(AtomicBool::new(true)),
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

        fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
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

    /// Fail 策略在首个失败后停止实际启动，但后续 server 仍以 skipped 失败进表。
    #[tokio::test]
    async fn fail_policy_stops_starting_but_records_the_remaining_servers() {
        // 第二个 transport 故意不提供：若实现仍在 Fail 后继续连接，就会用光剧本并
        // 产生 no scripted transport left 的失败原因，测试可据此发现回归。
        let host = McpHost::start_with(
            &settings(&["broken", "later"]),
            McpStartupPolicy::Fail,
            scripted_launcher(vec![MockTransport::failing("nope")]),
        )
        .await;

        let status = host.status();
        assert_eq!(status.len(), 2);
        assert_eq!(status[0].name, "broken");
        assert!(matches!(&status[0].state, ServerState::Failed { .. }));
        assert_eq!(status[1].name, "later");
        match &status[1].state {
            ServerState::Failed { reason, .. } => {
                assert!(reason.contains("skipped"), "reason: {reason}");
                assert!(reason.contains("broken"), "reason: {reason}");
            }
            other => panic!("expected a skipped failed server, got {other:?}"),
        }
        assert!(status[1].last_error_at.is_some());

        let transitions = host.take_transitions();
        let observed: Vec<(&str, &str)> = transitions
            .iter()
            .map(|change| (change.server.as_str(), change.state))
            .collect();
        assert_eq!(
            observed,
            vec![
                ("broken", "starting"),
                ("broken", "failed"),
                ("later", "failed"),
            ]
        );
    }

    /// 启动成功会依次广播 starting → ready，且 take_transitions 取走一次后清空。
    #[tokio::test]
    async fn start_records_starting_then_ready_transitions() {
        let host = McpHost::start_with(
            &settings(&["alpha"]),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![MockTransport::ready(&["a"])]),
        )
        .await;

        assert_eq!(
            host.take_transitions(),
            vec![
                StateChange::new("alpha", "starting", None),
                StateChange::new("alpha", "ready", None),
            ]
        );
        assert!(host.take_transitions().is_empty());
    }

    /// 握手失败会广播 starting → failed，detail 带上失败原因。
    #[tokio::test]
    async fn failed_start_records_starting_then_failed_transition() {
        let host = McpHost::start_with(
            &settings(&["crashy"]),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![MockTransport::failing("boom")]),
        )
        .await;

        let transitions = host.take_transitions();
        assert_eq!(transitions.len(), 2);
        assert_eq!(transitions[0], StateChange::new("crashy", "starting", None));
        assert_eq!(transitions[1].server, "crashy");
        assert_eq!(transitions[1].state, "failed");
        let detail = transitions[1].detail.as_deref().unwrap_or_default();
        assert!(detail.contains("handshake"), "detail: {detail}");
    }

    /// restart 广播 stopped → starting → ready，remove 广播 stopped。
    #[tokio::test]
    async fn remove_and_restart_emit_stopped_transitions() {
        let host = McpHost::start_with(
            &settings(&["flaky"]),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![
                MockTransport::ready(&["a"]),
                MockTransport::ready(&["b"]),
            ]),
        )
        .await;
        host.take_transitions();

        host.restart("flaky").await.expect("restart");
        let transitions = host.take_transitions();
        let observed: Vec<(&str, &str)> = transitions
            .iter()
            .map(|change| (change.server.as_str(), change.state))
            .collect();
        assert_eq!(
            observed,
            vec![
                ("flaky", "stopped"),
                ("flaky", "starting"),
                ("flaky", "ready")
            ]
        );

        host.remove("flaky").await.expect("remove");
        assert_eq!(
            host.take_transitions(),
            vec![StateChange::new("flaky", "stopped", None)]
        );
        assert!(host.status().is_empty());
    }

    /// 安装监听器后，之后的状态转换会实时回调。
    #[tokio::test]
    async fn listener_receives_transitions_after_start() {
        let host = McpHost::start_with(
            &McpSettings::default(),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![MockTransport::ready(&["a"])]),
        )
        .await;
        assert!(host.take_transitions().is_empty());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        host.set_listener(Arc::new(move |change: StateChange| {
            sink.lock().expect("listener lock").push(change);
        }));

        host.add(config("beta")).await.expect("add");
        let seen_guard = seen.lock().expect("listener lock");
        let observed: Vec<(&str, &str)> = seen_guard
            .iter()
            .map(|change| (change.server.as_str(), change.state))
            .collect();
        assert_eq!(observed, vec![("beta", "starting"), ("beta", "ready")]);
        // 实时回调之后，转换仍留在队列里供启动期补发逻辑去重使用。
        assert_eq!(host.take_transitions().len(), 2);
    }

    /// connect 完成前 status() 就能看到 Starting 中间态。
    #[tokio::test]
    async fn starting_state_is_visible_before_the_connect_finishes() {
        let host = McpHost::start_with(
            &McpSettings::default(),
            McpStartupPolicy::Warn,
            scripted_launcher(Vec::new()),
        )
        .await;
        host.take_transitions();

        host.begin_starting(&config("slow"));
        let status = host.status();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].name, "slow");
        assert_eq!(status[0].state, ServerState::Starting);
        assert_eq!(status[0].tool_count, 0);
        assert_eq!(
            host.take_transitions(),
            vec![StateChange::new("slow", "starting", None)]
        );
    }

    /// 子进程死亡后 status() 会纠正状态并广播一次 failed（不重复广播）。
    #[tokio::test]
    async fn dead_child_is_marked_failed_by_status_and_emits_transition() {
        let transport = MockTransport::ready(&["x"]);
        let alive = Arc::clone(&transport.alive);
        let host = McpHost::start_with(
            &settings(&["sudden"]),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![transport]),
        )
        .await;
        host.take_transitions();

        alive.store(false, Ordering::SeqCst);
        let status = host.status();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].tool_count, 0);
        assert!(status[0].last_error_at.is_some());
        match &status[0].state {
            ServerState::Failed {
                reason,
                stderr_tail,
            } => {
                assert!(reason.contains("exited"), "reason: {reason}");
                assert!(stderr_tail.is_empty(), "stderr: {stderr_tail:?}");
            }
            other => panic!("expected a failed server, got {other:?}"),
        }
        let transitions = host.take_transitions();
        assert_eq!(transitions.len(), 1);
        assert_eq!(transitions[0].state, "failed");
        assert!(transitions[0]
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("exited"));

        // 再查一次不应重复广播。
        host.status();
        assert!(host.take_transitions().is_empty());
    }

    /// register_tools 注册前刷新存活：死掉的 server 不注入工具。
    #[tokio::test]
    async fn register_tools_refreshes_liveness_before_registering() {
        let transport = MockTransport::ready(&["ping"]);
        let alive = Arc::clone(&transport.alive);
        let host = McpHost::start_with(
            &settings(&["gone"]),
            McpStartupPolicy::Warn,
            scripted_launcher(vec![transport]),
        )
        .await;
        alive.store(false, Ordering::SeqCst);

        let mut registry = Registry::new();
        let registered = host.register_tools(&mut registry).await.expect("register");
        assert!(registered.is_empty(), "registered: {registered:?}");
        assert!(registry.names().is_empty());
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
