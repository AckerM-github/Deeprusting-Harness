//! 后台子代理：spawn 立即返回，之后按名字 list、wait、send_message、interrupt。
//!
//! 这是 [`SubagentHost`] 的异步对手：host 仍持有 provider、模型、工具集与日志目录，
//! [`TeamRuntime`] 另加活着的子代理注册表，并把五个团队工具交给模型。子代理比启动
//! 它的工具调用活得久，而工具只能在自己的调用期间发效果：spawn 只记初始
//! `task.state`，终态由 list/wait 首次观察时补记；本模块不写会话日志，进度是暂态。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use drust_core::{now_ms, SessionId};
use drust_session::RunStatus;
use drust_tools::{Result as ToolResult, Tool, ToolContext, ToolError, ToolOutcome};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};

use crate::progress::PROGRESS_CAPACITY;
use crate::progress::{finish_reason, ProgressHooks, ProgressReceiver, ProgressState, ProgressTx};
use crate::{ParentInfo, SubagentHost, SubagentOutcome, SubagentSpec, TeamError};

/// 运行中子代理最多可排队的后续消息数。
const INBOX_CAPACITY: usize = 64;

/// `wait_agent` 工具调用的默认等待预算是毫秒数。
const DEFAULT_WAIT_MS: u64 = 30_000;

/// `wait_agent` 等待预算的硬上限（毫秒）。
const MAX_WAIT_MS: u64 = 600_000;

/// `interrupt` 等待子代理进入终态的最长时间。
const INTERRUPT_GRACE: Duration = Duration::from_secs(2);

/// 各工具对每个 agent 回显的子代理文本上限。
const TEXT_LIMIT: usize = 1500;

/// 运行时正在跟踪的一个子代理，以调用方视角描述。
#[derive(Debug, Clone)]
pub struct AgentHandle {
    /// 运行时分配的名字，例如 `agent-1`。
    pub name: String,
    /// 子会话日志的会话 id。
    pub session_id: SessionId,
    /// 当前状态：子 run 结束前一直是 `Running`。
    pub status: RunStatus,
    /// 子代理停止后的最后一条 assistant 文本。
    pub text: Option<String>,
    /// 子代理所有轮次的模型调用总数。
    pub steps: u32,
    /// 子代理所有轮次的工具调用总数。
    pub tool_calls: u32,
    /// 子代理所有轮次消耗的 prompt token 数。
    pub input_tokens: u64,
    /// 子代理所有轮次消耗的 completion token 数。
    pub output_tokens: u64,
    /// spawn 时的墙上时间，Unix 纪元起的毫秒数。
    pub started_ms: i64,
    /// 该子代理的实时进度；字段私有，发送端只由本模块持有。
    progress: Arc<ProgressState>,
}

impl AgentHandle {
    /// 订阅子 run 的实时进度。
    ///
    /// 每个接收端从当前位置开始，所以要先订阅再等子代理，才能看到它的事件。
    /// 投递是尽力而为的：跟不上的接收端丢弃最旧的事件，并在
    /// [`AgentHandle::progress_lagged`] 里累计丢弃量。
    pub fn subscribe(&self) -> ProgressReceiver {
        self.progress.subscribe()
    }

    /// 因接收端落后而丢弃的进度事件数。
    ///
    /// 计数器属于子代理，由它发出的所有接收端共享；因此一直闲置的监听者
    /// 也可能被计入它从未读过的事件。
    pub fn progress_lagged(&self) -> u64 {
        self.progress.lagged()
    }

    /// 该子代理到目前为止发布过的进度事件数。
    ///
    /// 事件只有送达至少一个接收端才计数；无人观察的子代理计数为 0
    /// 也照常正常结束。
    pub fn progress_count(&self) -> u64 {
        self.progress.emitted()
    }
}

/// `spawn` 在子代理结束前很久就立即返回的东西。
#[derive(Debug, Clone)]
pub struct SpawnedAgent {
    /// 运行时分配、用于寻址子代理的名字。
    pub name: String,
    /// 子会话日志的会话 id；该 id 同时是效果里的 task id。
    pub session_id: SessionId,
    /// `task.state` 效果中使用的 task id。
    pub task_id: String,
}

/// 后台子代理的注册表，每个运行时对应一个父会话。
///
/// 故意不实现 Clone：把它放在 `Arc` 后、与它构建出的工具共享，
/// 做法与 [`SubagentHost`] 一致。
pub struct TeamRuntime {
    host: Arc<SubagentHost>,
    parent: ParentInfo,
    inner: Arc<Mutex<Inner>>,
    /// 每个子代理进度广播的容量。
    progress_capacity: usize,
    /// 会话级接收端，每个子代理的进度都会转发进去。
    ///
    /// 用锁包起来是为了让运行时被缓存复用后还能换总线（新一轮的接收端是新的），
    /// 不必让宿主重建整个运行时、丢掉还活着的子代理。
    bus: Arc<Mutex<Option<ProgressTx>>>,
    changed: watch::Sender<u64>,
}

/// 注册表本体，由一把互斥锁保护。
#[derive(Default)]
struct Inner {
    next_seq: u64,
    slots: Vec<Slot>,
}

/// 注册表的一行：公开句柄，加上运行时才需要的内部状态。
struct Slot {
    handle: AgentHandle,
    cancel: Arc<AtomicBool>,
    inbox: Option<mpsc::Sender<String>>,
    /// 与初始 `task.state` 效果一起记录的一行标题。
    title: String,
    /// 该行是否已经发过终态 `task.state` 效果。
    reported: bool,
    /// 把该子代理的进度转发到会话总线的后台任务；终态时 abort 回收。
    forward: Option<tokio::task::JoinHandle<()>>,
}

impl TeamRuntime {
    /// 包装 host 与该运行时代表其委派的父会话。
    ///
    /// 每个子代理都把该父会话记成自己的 `parent_id`，深度检查也用它算。
    pub fn new(host: Arc<SubagentHost>, parent: ParentInfo) -> Arc<Self> {
        Self::with_progress_capacity(host, parent, PROGRESS_CAPACITY)
    }

    /// 包装 host 与父会话，并指定每个子代理的进度缓冲大小。
    ///
    /// 落后超过 `progress_capacity` 个事件的接收端丢最旧的而不是阻塞运行；
    /// 除测试外一般不需要 [`PROGRESS_CAPACITY`] 以外的值。
    pub fn with_progress_capacity(
        host: Arc<SubagentHost>,
        parent: ParentInfo,
        progress_capacity: usize,
    ) -> Arc<Self> {
        Self::with_bus(host, parent, progress_capacity, None)
    }

    /// 包装 host 与父会话，并把每个子代理的进度汇总到一条总线上。
    ///
    /// 总线按会话而非按子代理：前端订阅一次就能用同一个接收端看到所有运行中的
    /// 子代理。每个子代理从自己的后台任务转发进来，慢消费者拖不住运行；它漏掉
    /// 的事件由广播通道丢弃。
    pub fn with_progress_bus(
        host: Arc<SubagentHost>,
        parent: ParentInfo,
        bus: ProgressTx,
    ) -> Arc<Self> {
        Self::with_bus(host, parent, PROGRESS_CAPACITY, Some(bus))
    }

    /// 所有公开构造函数最终都汇聚到这里。
    fn with_bus(
        host: Arc<SubagentHost>,
        parent: ParentInfo,
        progress_capacity: usize,
        bus: Option<ProgressTx>,
    ) -> Arc<Self> {
        let (changed, _receiver) = watch::channel(0u64);
        Arc::new(Self {
            host,
            parent,
            inner: Arc::new(Mutex::new(Inner::default())),
            progress_capacity: progress_capacity.max(1),
            bus: Arc::new(Mutex::new(bus)),
            changed,
        })
    }

    /// 为该子代理起一个把进度转发到当前会话总线的后台任务。
    ///
    /// 当前没配总线时返回 `None`：这时保持「无人观察的子代理进度计数为 0」的
    /// 既有语义，也不白起一个任务。句柄由调用方存进 slot，终态时 abort。
    fn start_forwarder(&self, handle: &AgentHandle) -> Option<tokio::task::JoinHandle<()>> {
        // 总线互斥锁中毒只说明别处 panic 过，读到的值仍然可用；换总线是尽力而为。
        let bus = self.bus.lock().ok().and_then(|slot| slot.clone())?;
        let mut events = handle.subscribe();
        Some(tokio::spawn(async move {
            while let Some(progress) = events.recv().await {
                // 总线暂时/永久没有接收端时 send 会失败：转发是尽力而为，
                // 继续等下一条即可，任务的生命周期由终态 abort 控制。
                let _ = bus.send(progress);
            }
        }))
    }

    /// 换掉会话级进度总线；`None` 表示停掉转发。
    ///
    /// 宿主可能把 [`TeamRuntime`] 缓存到会话之外复用：新一轮的接收端是新的，
    /// 旧总线已经没人读了。换总线时先回收所有旧转发任务，再给仍在运行的子代理
    /// 按新总线重起转发；已结束的子代理不需要转发。
    pub fn set_progress_bus(&self, bus: Option<ProgressTx>) {
        if let Ok(mut current) = self.bus.lock() {
            *current = bus;
        }
        // 先只取仍在运行的句柄，避免持着注册表锁去 spawn 任务。
        let handles: Vec<AgentHandle> = {
            let mut registry = self.inner();
            for slot in &mut registry.slots {
                if let Some(forward) = slot.forward.take() {
                    forward.abort();
                }
            }
            registry
                .slots
                .iter()
                .filter(|slot| slot.handle.status == RunStatus::Running)
                .map(|slot| slot.handle.clone())
                .collect()
        };
        let forwards: Vec<(String, Option<tokio::task::JoinHandle<()>>)> = handles
            .iter()
            .map(|handle| (handle.name.clone(), self.start_forwarder(handle)))
            .collect();
        let mut registry = self.inner();
        for (name, forward) in forwards {
            if let Some(slot) = registry
                .slots
                .iter_mut()
                .find(|slot| slot.handle.name == name)
            {
                slot.forward = forward;
            }
        }
    }

    /// 仍未结束的进度转发任务数；诊断用，子代理到终态后应归零。
    pub fn live_progress_forwarders(&self) -> usize {
        self.inner()
            .slots
            .iter()
            .filter(|slot| {
                slot.forward
                    .as_ref()
                    .is_some_and(|forward| !forward.is_finished())
            })
            .count()
    }

    /// 启动子代理并立即返回句柄，不等它跑完。
    ///
    /// 深度上限是同步检查的，被拒绝的 spawn 不会创建会话文件、也不会留下注册表
    /// 行；只能更晚失败的部分（会话目录、子会话日志）改成把该行标成 `Failed`，
    /// 因为那时调用方已经拿到句柄了。
    pub async fn spawn(&self, spec: SubagentSpec) -> Result<SpawnedAgent, TeamError> {
        self.host.ensure_depth(&self.parent)?;
        let session_id = SessionId::new();
        let (inbox, receiver) = mpsc::channel(INBOX_CAPACITY);
        let cancel = Arc::new(AtomicBool::new(false));
        let task_id = session_id.as_str().to_string();
        let title = title_of(&spec.prompt);
        let (name, progress, handle) = {
            let mut inner = self.inner();
            inner.next_seq += 1;
            let name = format!("agent-{}", inner.next_seq);
            let progress = Arc::new(ProgressState::with_capacity(
                name.clone(),
                self.progress_capacity,
            ));
            let handle = AgentHandle {
                name: name.clone(),
                session_id: session_id.clone(),
                status: RunStatus::Running,
                text: None,
                steps: 0,
                tool_calls: 0,
                input_tokens: 0,
                output_tokens: 0,
                started_ms: now_ms(),
                progress: Arc::clone(&progress),
            };
            (name, progress, handle)
        };
        // 转发任务必须在子代理开跑之前订阅好，否则最早的进度会漏；句柄存进 slot，
        // 终态时主动 abort 回收（不存的话任务会一直活到运行时被丢弃）。
        let forward = self.start_forwarder(&handle);
        self.inner().slots.push(Slot {
            handle: handle.clone(),
            cancel: Arc::clone(&cancel),
            inbox: Some(inbox),
            title,
            reported: false,
            forward,
        });

        let host = Arc::clone(&self.host);
        let parent = self.parent.clone();
        let inner = Arc::clone(&self.inner);
        let changed = self.changed.clone();
        let spawned_name = name.clone();
        let child_session = session_id.clone();
        tokio::spawn(async move {
            let result = host
                .spawn_interactive(
                    child_session,
                    &parent,
                    spec,
                    Arc::clone(&cancel),
                    receiver,
                    Some(Arc::new(ProgressHooks::new(Arc::clone(&progress)))),
                )
                .await;
            let terminal = {
                let mut registry = lock(&inner);
                let slot = registry
                    .slots
                    .iter_mut()
                    .find(|slot| slot.handle.name == spawned_name);
                slot.map(|slot| {
                    record(&mut slot.handle, result);
                    slot.inbox = None;
                    (
                        slot.handle.status,
                        slot.handle.text.clone(),
                        slot.forward.take(),
                    )
                })
            };
            // 运行时自己的状态才是权威，可能和 hooks 看到的不同（interrupt 能把
            // 已完成的 run 变成 cancelled）；只在两者不同时补发纠正事件。
            if let Some((status, text, forward)) = terminal {
                let status = status_str(status);
                progress.finish_if_changed(
                    status,
                    finish_reason(status, text.as_deref().unwrap_or_default()),
                );
                // 终态进度已经发出，转发任务到此无事可做；主动 abort 回收，
                // 否则它会一直挂在进度通道上，随运行时一起泄漏。
                if let Some(forward) = forward {
                    forward.abort();
                }
            }
            changed.send_modify(|version| *version += 1);
        });

        Ok(SpawnedAgent {
            name,
            session_id,
            task_id,
        })
    }

    /// 按 spawn 顺序快照所有子代理。
    pub fn list(&self) -> Vec<AgentHandle> {
        self.inner()
            .slots
            .iter()
            .map(|slot| slot.handle.clone())
            .collect()
    }

    /// 等到每个被点名的子代理进入终态。
    ///
    /// 传空列表表示等待运行时当前已知的所有子代理（等待期间新 spawn 的也会被
    /// 纳入）。运行时不认识的名字会被忽略，超时返回当前快照而不是报错：
    /// 等待是尽力而为，不是承诺。
    pub async fn wait(&self, names: &[String], timeout: Option<Duration>) -> Vec<AgentHandle> {
        let mut changed = self.changed.subscribe();
        let deadline = timeout.map(|timeout| tokio::time::Instant::now() + timeout);
        loop {
            let snapshot = self.snapshot(names);
            if snapshot
                .iter()
                .all(|handle| handle.status != RunStatus::Running)
            {
                return snapshot;
            }
            match deadline {
                None => {
                    if changed.changed().await.is_err() {
                        return self.snapshot(names);
                    }
                }
                Some(deadline) => {
                    if tokio::time::Instant::now() >= deadline {
                        return snapshot;
                    }
                    tokio::select! {
                        _ = changed.changed() => {}
                        () = tokio::time::sleep_until(deadline) => {
                            return self.snapshot(names);
                        }
                    }
                }
            }
        }
    }

    /// 给运行中的子代理再送一条用户消息。
    ///
    /// 该消息在子代理自己的会话里、由它的下一轮回答。
    ///
    /// # Errors
    ///
    /// 已进入终态的子代理、从未 spawn 过的名字，或 inbox 已关闭时返回
    /// [`TeamError::UnknownAgent`]。
    pub async fn send(&self, name: &str, message: &str) -> Result<(), TeamError> {
        let inbox = {
            let registry = self.inner();
            let slot = registry
                .slots
                .iter()
                .find(|slot| slot.handle.name == name)
                .ok_or_else(|| TeamError::UnknownAgent {
                    name: name.to_string(),
                })?;
            if slot.handle.status != RunStatus::Running {
                return Err(TeamError::UnknownAgent {
                    name: name.to_string(),
                });
            }
            slot.inbox.clone().ok_or_else(|| TeamError::UnknownAgent {
                name: name.to_string(),
            })?
        };
        inbox
            .send(message.to_string())
            .await
            .map_err(|_| TeamError::UnknownAgent {
                name: name.to_string(),
            })
    }

    /// 停止一个子代理，最多等两秒让它进入终态。
    ///
    /// 已结束的子代理不做处理。
    ///
    /// # Errors
    ///
    /// 不认识的名字返回 [`TeamError::UnknownAgent`]；等待终态超时不算错误。
    pub async fn interrupt(&self, name: &str) -> Result<(), TeamError> {
        let (cancel, running) = {
            let registry = self.inner();
            let slot = registry
                .slots
                .iter()
                .find(|slot| slot.handle.name == name)
                .ok_or_else(|| TeamError::UnknownAgent {
                    name: name.to_string(),
                })?;
            (
                Arc::clone(&slot.cancel),
                slot.handle.status == RunStatus::Running,
            )
        };
        if !running {
            return Ok(());
        }
        cancel.store(true, Ordering::SeqCst);
        let _ = self.wait(&[name.to_string()], Some(INTERRUPT_GRACE)).await;
        Ok(())
    }

    /// 构造一个绑定到本运行时的、面向模型的工具。
    pub fn tool(self: &Arc<Self>, kind: ToolKind) -> Arc<dyn Tool> {
        Arc::new(RuntimeTool {
            runtime: Arc::clone(self),
            kind,
        })
    }

    /// 按注册顺序构造所有面向模型的工具。
    pub fn tools(self: &Arc<Self>) -> Vec<Arc<dyn Tool>> {
        ToolKind::ALL.iter().map(|kind| self.tool(*kind)).collect()
    }

    /// 记录本次观察第一次看到的那些终态。
    ///
    /// 后台子代理比启动它的调用活得久，所以它的终态只能在之后某次工具调用尚未
    /// 结束时写入。由 `wait_agent`/`list_agents` 返回这些效果能保证日志诚实：
    /// 事件时间是观察时间，且每个状态转换恰好上报一次。
    fn observe_terminal(&self, handles: &[AgentHandle]) -> Vec<(String, Value)> {
        let mut inner = self.inner();
        let mut effects = Vec::new();
        for handle in handles {
            if handle.status == RunStatus::Running {
                continue;
            }
            let Some(slot) = inner
                .slots
                .iter_mut()
                .find(|slot| slot.handle.name == handle.name)
            else {
                continue;
            };
            if slot.reported {
                continue;
            }
            slot.reported = true;
            let detail = slot
                .handle
                .text
                .as_deref()
                .map(|text| summarize(text, 200))
                .filter(|text| !text.is_empty());
            effects.push((
                "task.state".to_string(),
                json!({
                    "task_id": slot.handle.session_id.as_str(),
                    "status": status_str(slot.handle.status),
                    "title": slot.title,
                    "detail": detail,
                }),
            ));
        }
        effects
    }

    /// 快照被点名的子代理；`names` 为空时快照全部。
    fn snapshot(&self, names: &[String]) -> Vec<AgentHandle> {
        self.inner()
            .slots
            .iter()
            .filter(|slot| names.is_empty() || names.contains(&slot.handle.name))
            .map(|slot| slot.handle.clone())
            .collect()
    }

    /// 锁注册表，互斥锁中毒时也照常取用。
    fn inner(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }
}

/// 锁注册表互斥锁；中毒视为与本次逻辑无关的失败并继续使用内部数据。
fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 把已结束子代理的结果抄进它的公开句柄。
fn record(handle: &mut AgentHandle, result: Result<SubagentOutcome, TeamError>) {
    match result {
        Ok(outcome) => {
            handle.status = outcome.status;
            handle.text = non_empty(outcome.text);
            handle.steps = outcome.steps;
            handle.tool_calls = outcome.tool_calls;
            handle.input_tokens = outcome.input_tokens;
            handle.output_tokens = outcome.output_tokens;
        }
        Err(TeamError::Cancelled) => {
            handle.status = RunStatus::Cancelled;
            handle.text = None;
        }
        Err(err) => {
            handle.status = RunStatus::Failed;
            handle.text = Some(err.to_string());
        }
    }
}

/// 只保留有信息的文本；空白最终消息收敛为 `None`。
fn non_empty(text: String) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// run 状态的线上名称，与 `task.state` 的词汇表一致。
fn status_str(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

/// 折叠空白后只保留前 `limit` 个字符。
fn summarize(text: &str, limit: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

/// 为 spawn 出的任务生成一行短标题。
fn title_of(prompt: &str) -> String {
    summarize(prompt, 40)
}

/// 为 `list_agents` 与 `wait_agent` 的结果生成每个 agent 一行。
fn format_handle(handle: &AgentHandle) -> String {
    let mut line = format!(
        "{} {} session={} steps={} tool_calls={} tokens={}/{} progress={}",
        handle.name,
        status_str(handle.status),
        handle.session_id,
        handle.steps,
        handle.tool_calls,
        handle.input_tokens,
        handle.output_tokens,
        handle.progress_count()
    );
    if let Some(text) = &handle.text {
        let text = summarize(text, TEXT_LIMIT);
        if !text.is_empty() {
            line.push_str(" text=");
            line.push_str(&text);
        }
    }
    line
}

/// 把多个句柄拼成工具返回的多行文本。
fn format_handles(handles: &[AgentHandle]) -> String {
    if handles.is_empty() {
        return "(no agents)".to_string();
    }
    handles
        .iter()
        .map(format_handle)
        .collect::<Vec<_>>()
        .join("\n")
}

/// [`RuntimeTool`] 向模型暴露的是哪一种运行时能力。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    /// 启动子代理并立即返回。
    SpawnAgent,
    /// 等待被点名的子代理进入终态。
    WaitAgent,
    /// 快照运行时已知的所有子代理。
    ListAgents,
    /// 给运行中的子代理再送一条用户消息。
    SendMessage,
    /// 停止一个子代理。
    InterruptAgent,
}

impl ToolKind {
    /// 运行时能交给模型的全部工具，按注册顺序排列。
    pub const ALL: [ToolKind; 5] = [
        ToolKind::SpawnAgent,
        ToolKind::WaitAgent,
        ToolKind::ListAgents,
        ToolKind::SendMessage,
        ToolKind::InterruptAgent,
    ];

    /// 模型看到的准确工具名。
    pub fn tool_name(self) -> &'static str {
        match self {
            ToolKind::SpawnAgent => "spawn_agent",
            ToolKind::WaitAgent => "wait_agent",
            ToolKind::ListAgents => "list_agents",
            ToolKind::SendMessage => "send_message",
            ToolKind::InterruptAgent => "interrupt_agent",
        }
    }

    /// 供模型阅读的工具用途说明。
    fn description(self) -> &'static str {
        match self {
            ToolKind::SpawnAgent => {
                "Start a subagent in its own session and return at once, without \
                 waiting for it to finish. Use wait_agent or list_agents to learn \
                 how it ended, send_message to give it more work, and \
                 interrupt_agent to stop it."
            }
            ToolKind::WaitAgent => {
                "Wait until the named subagents reach a terminal state, then report \
                 each one. A timeout returns the current state instead of failing."
            }
            ToolKind::ListAgents => {
                "Report every subagent this runtime knows: name, status, session, \
                 steps, tool calls, token usage, and last text."
            }
            ToolKind::SendMessage => {
                "Deliver another user message to a running subagent; it is answered \
                 in the subagent's next turn, in its own session."
            }
            ToolKind::InterruptAgent => {
                "Stop a running subagent and wait up to two seconds for it to settle."
            }
        }
    }

    /// 工具参数的 JSON schema。
    fn schema(self) -> Value {
        match self {
            ToolKind::SpawnAgent => json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string"},
                    "system": {"type": "string"},
                    "model": {"type": "string"}
                },
                "required": ["prompt"]
            }),
            ToolKind::WaitAgent => json!({
                "type": "object",
                "properties": {
                    "names": {"type": "array", "items": {"type": "string"}},
                    "timeout_ms": {"type": "integer", "minimum": 0, "maximum": MAX_WAIT_MS}
                }
            }),
            ToolKind::ListAgents => json!({
                "type": "object",
                "properties": {}
            }),
            ToolKind::SendMessage => json!({
                "type": "object",
                "properties": {
                    "agent": {"type": "string"},
                    "message": {"type": "string"}
                },
                "required": ["agent", "message"]
            }),
            ToolKind::InterruptAgent => json!({
                "type": "object",
                "properties": {
                    "agent": {"type": "string"}
                },
                "required": ["agent"]
            }),
        }
    }
}

/// 由共享 [`TeamRuntime`] 支撑的、面向模型的单个工具。
struct RuntimeTool {
    runtime: Arc<TeamRuntime>,
    kind: ToolKind,
}

impl RuntimeTool {
    /// 解析必填且非空白的字符串参数。
    fn required<'a>(args: &'a Value, key: &str) -> ToolResult<&'a str> {
        args.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                ToolError::InvalidArgs(format!("{key} is required and must not be blank"))
            })
    }

    /// 解析 `wait_agent` 可选的 agent 名单；单字符串与数组都接受。
    fn parse_names(args: &Value) -> ToolResult<Vec<String>> {
        match args.get("names") {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::String(name)) => Ok(vec![name.clone()]),
            Some(Value::Array(items)) => {
                let mut names = Vec::with_capacity(items.len());
                for item in items {
                    let name = item.as_str().ok_or_else(|| {
                        ToolError::InvalidArgs(
                            "every entry of names must be an agent name string".to_string(),
                        )
                    })?;
                    names.push(name.to_string());
                }
                Ok(names)
            }
            Some(_) => Err(ToolError::InvalidArgs(
                "names must be an array of agent name strings".to_string(),
            )),
        }
    }

    /// `spawn_agent`：启动子代理并立刻返回它的名字。
    async fn spawn_agent(&self, args: Value) -> ToolResult<ToolOutcome> {
        let prompt = Self::required(&args, "prompt")?.trim().to_string();
        let system = args
            .get("system")
            .and_then(Value::as_str)
            .map(str::to_string);
        let model = args
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string);
        let spec = SubagentSpec {
            prompt: prompt.clone(),
            system,
            model,
            ..SubagentSpec::default()
        };
        match self.runtime.spawn(spec).await {
            Ok(spawned) => {
                // 终态不能从这里写入：子代理结束前这次调用早就返回了。
                // 现在只有 "running" 为真，其余状态由之后的调用以文本形式报告。
                let effect = json!({
                    "task_id": spawned.task_id,
                    "status": "running",
                    "title": title_of(&prompt),
                    "detail": Value::Null,
                });
                let content = format!("spawned {} (session {})", spawned.name, spawned.session_id);
                Ok(ToolOutcome::ok(content).with_effect("task.state", effect))
            }
            Err(err) => Ok(ToolOutcome::error(err.to_string())),
        }
    }

    /// `wait_agent`：有界阻塞一段时间，然后报告每个被点名的子代理。
    async fn wait_agent(&self, args: Value) -> ToolResult<ToolOutcome> {
        let names = Self::parse_names(&args)?;
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_WAIT_MS)
            .min(MAX_WAIT_MS);
        let handles = self
            .runtime
            .wait(&names, Some(Duration::from_millis(timeout_ms)))
            .await;
        Ok(self.with_terminal_effects(ToolOutcome::ok(format_handles(&handles)), &handles))
    }

    /// `list_agents`：只做快照，绝不等待。
    fn list_agents(&self) -> ToolOutcome {
        let handles = self.runtime.list();
        self.with_terminal_effects(ToolOutcome::ok(format_handles(&handles)), &handles)
    }

    /// 为首次观察到的终态附加 `task.state` 效果。
    fn with_terminal_effects(&self, outcome: ToolOutcome, handles: &[AgentHandle]) -> ToolOutcome {
        let mut outcome = outcome;
        for (kind, data) in self.runtime.observe_terminal(handles) {
            outcome = outcome.with_effect(kind, data);
        }
        outcome
    }

    /// `send_message`：给运行中的子代理排队一条用户消息。
    async fn send_message(&self, args: Value) -> ToolResult<ToolOutcome> {
        let agent = Self::required(&args, "agent")?;
        let message = Self::required(&args, "message")?;
        match self.runtime.send(agent, message.trim()).await {
            Ok(()) => Ok(ToolOutcome::ok(format!("sent a message to {agent}"))),
            Err(err) => Ok(ToolOutcome::error(err.to_string())),
        }
    }

    /// `interrupt_agent`：停止一个子代理并等它稳定下来。
    async fn interrupt_agent(&self, args: Value) -> ToolResult<ToolOutcome> {
        let agent = Self::required(&args, "agent")?;
        match self.runtime.interrupt(agent).await {
            Ok(()) => Ok(ToolOutcome::ok(format!("interrupted {agent}"))),
            Err(err) => Ok(ToolOutcome::error(err.to_string())),
        }
    }
}

#[async_trait::async_trait]
impl Tool for RuntimeTool {
    fn name(&self) -> &str {
        self.kind.tool_name()
    }

    fn description(&self) -> &str {
        self.kind.description()
    }

    fn schema(&self) -> Value {
        self.kind.schema()
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> ToolResult<ToolOutcome> {
        match self.kind {
            ToolKind::SpawnAgent => self.spawn_agent(args).await,
            ToolKind::WaitAgent => self.wait_agent(args).await,
            ToolKind::ListAgents => Ok(self.list_agents()),
            ToolKind::SendMessage => self.send_message(args).await,
            ToolKind::InterruptAgent => self.interrupt_agent(args).await,
        }
    }
}
