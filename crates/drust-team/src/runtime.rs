//! Background subagents: spawn returns at once, then list, wait, message, or
//! interrupt children by name.
//!
//! This is the asynchronous counterpart of [`SubagentHost`]. The host still
//! owns the provider, model, tool set and sessions directory; a
//! [`TeamRuntime`] adds a registry of the children that are alive right now
//! and hands a model the five tools an agent team needs: `spawn_agent`,
//! `wait_agent`, `list_agents`, `send_message`, and `interrupt_agent`.
//!
//! # What a background child can and cannot report
//!
//! A child started here outlives the tool call that started it. A tool may
//! only emit effects during its own call, so the spawn records the initial
//! `task.state` (status `running`) and nothing after that. The first
//! `list_agents` or `wait_agent` call that observes a terminal state records it
//! as a `task.state` effect at *observation* time (each transition is reported
//! once), so the parent log does not stay stuck on `running`. The child session
//! log remains the durable record.
//!
//! # Follow-up messages
//!
//! `send_message` hands a running child another user message. The runtime
//! keeps the child loop open between turns for a short grace period, so a
//! message sent right after spawning still lands in the child's next turn; the
//! message becomes a normal user turn in the child's own log.
//!
//! # Live progress
//!
//! A child also reports while it runs: every spawn gets a broadcast channel,
//! and [`AgentHandle::subscribe`] hands the caller a receiver for the child's
//! tool calls, text deltas, and final status without waiting for it. Progress
//! is transient and deliberately never written to the session log.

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

/// How many follow-up messages a running child may queue.
const INBOX_CAPACITY: usize = 64;

/// Default budget for the `wait_agent` tool call.
const DEFAULT_WAIT_MS: u64 = 30_000;

/// Hard cap for the `wait_agent` tool budget.
const MAX_WAIT_MS: u64 = 600_000;

/// How long `interrupt` waits for the child to reach a terminal state.
const INTERRUPT_GRACE: Duration = Duration::from_secs(2);

/// How much child text the tools echo back per agent.
const TEXT_LIMIT: usize = 1500;

/// A child the runtime is tracking, as seen by the caller.
#[derive(Debug, Clone)]
pub struct AgentHandle {
    /// Runtime-assigned name, such as `agent-1`.
    pub name: String,
    /// Session id of the child log.
    pub session_id: SessionId,
    /// Current state: `Running` until the child's run reaches its end.
    pub status: RunStatus,
    /// Last assistant text, once the child stopped.
    pub text: Option<String>,
    /// Model calls across every turn of the child.
    pub steps: u32,
    /// Tool calls across every turn of the child.
    pub tool_calls: u32,
    /// Prompt tokens across every turn of the child.
    pub input_tokens: u64,
    /// Completion tokens across every turn of the child.
    pub output_tokens: u64,
    /// Wall-clock spawn time in milliseconds since the Unix epoch.
    pub started_ms: i64,
    /// Live progress of this child; private so the sender stays owned here.
    progress: Arc<ProgressState>,
}

impl AgentHandle {
    /// Subscribe to live progress from the child run.
    ///
    /// Each returned receiver starts at the current position, so subscribe
    /// before waiting on the child to observe its events. Delivery is
    /// best-effort: a receiver that cannot keep up drops the oldest events and
    /// counts the loss in [`AgentHandle::progress_lagged`].
    pub fn subscribe(&self) -> ProgressReceiver {
        self.progress.subscribe()
    }

    /// How many progress events were dropped because a receiver fell behind.
    ///
    /// The counter belongs to the child and is shared by every receiver it
    /// handed out, so an idle listener can also be charged for events it
    /// never read.
    pub fn progress_lagged(&self) -> u64 {
        self.progress.lagged()
    }

    /// How many progress events this child has published so far.
    ///
    /// An event counts once it reaches at least one receiver; a child nobody
    /// watches can run with a count of zero and still complete normally.
    pub fn progress_count(&self) -> u64 {
        self.progress.emitted()
    }
}

/// What `spawn` hands back immediately, long before the child finishes.
#[derive(Debug, Clone)]
pub struct SpawnedAgent {
    /// Runtime-assigned name used to address the child.
    pub name: String,
    /// Session id of the child log; its id is also the task id of the effect.
    pub session_id: SessionId,
    /// Task id used in the `task.state` effect.
    pub task_id: String,
}

/// Registry of background subagents, one parent per runtime.
///
/// Clone-free by design: hold it behind an `Arc` and share it with the tools
/// it builds, exactly like [`SubagentHost`].
pub struct TeamRuntime {
    host: Arc<SubagentHost>,
    parent: ParentInfo,
    inner: Arc<Mutex<Inner>>,
    /// Capacity of each child's progress broadcast.
    progress_capacity: usize,
    /// Optional session-wide sink every child's progress is relayed into.
    bus: Option<ProgressTx>,
    changed: watch::Sender<u64>,
}

/// The registry itself, guarded by one mutex.
#[derive(Default)]
struct Inner {
    next_seq: u64,
    slots: Vec<Slot>,
}

/// One registry row: the public handle plus what only the runtime needs.
struct Slot {
    handle: AgentHandle,
    cancel: Arc<AtomicBool>,
    inbox: Option<mpsc::Sender<String>>,
    /// One-line title recorded with the initial `task.state` effect.
    title: String,
    /// Whether a terminal `task.state` effect was already emitted for this row.
    reported: bool,
}

impl TeamRuntime {
    /// Wrap a host and the parent session the runtime delegates for.
    ///
    /// Every child records that parent as its `parent_id`, and depth checks
    /// use that parent's depth.
    pub fn new(host: Arc<SubagentHost>, parent: ParentInfo) -> Arc<Self> {
        Self::with_progress_capacity(host, parent, PROGRESS_CAPACITY)
    }

    /// Wrap a host and parent, sizing each child's progress buffer.
    ///
    /// A receiver that lags the child by more than `progress_capacity` events
    /// loses the oldest ones instead of blocking the run. Only tests need a
    /// size other than [`PROGRESS_CAPACITY`].
    pub fn with_progress_capacity(
        host: Arc<SubagentHost>,
        parent: ParentInfo,
        progress_capacity: usize,
    ) -> Arc<Self> {
        Self::with_bus(host, parent, progress_capacity, None)
    }

    /// Wrap a host and parent and relay every child's progress to one bus.
    ///
    /// The bus is per session, not per child: a front end subscribes once and
    /// sees every running child through the same receiver. Each child forwards
    /// into it from a background task, so a slow consumer can never hold up a
    /// run; events it misses are dropped by the broadcast channel.
    pub fn with_progress_bus(
        host: Arc<SubagentHost>,
        parent: ParentInfo,
        bus: ProgressTx,
    ) -> Arc<Self> {
        Self::with_bus(host, parent, PROGRESS_CAPACITY, Some(bus))
    }

    /// The single constructor every public one funnels through.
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
            bus,
            changed,
        })
    }

    /// Start a child and return its handle without waiting for the run.
    ///
    /// The depth limit is checked synchronously, so a refused spawn creates no
    /// session file and no registry row. Anything that can only fail later
    /// (the sessions directory, the child log) is reported as a `Failed` row
    /// instead, because by then the caller already owns the handle.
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
            inner.slots.push(Slot {
                handle: handle.clone(),
                cancel: Arc::clone(&cancel),
                inbox: Some(inbox),
                title,
                reported: false,
            });
            (name, progress, handle)
        };

        if let Some(bus) = self.bus.clone() {
            // Relay this child's events into the session bus from its own task:
            // the child never waits for a consumer, and the relay ends when the
            // child's progress channel closes (its state is dropped).
            let mut events = handle.subscribe();
            tokio::spawn(async move {
                while let Some(progress) = events.recv().await {
                    let _ = bus.send(progress);
                }
            });
        }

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
                registry
                    .slots
                    .iter_mut()
                    .find(|slot| slot.handle.name == spawned_name)
                    .map(|slot| {
                        record(&mut slot.handle, result);
                        slot.inbox = None;
                        (slot.handle.status, slot.handle.text.clone())
                    })
            };
            // The runtime's own status is authoritative and may differ from
            // what the hooks saw (an interrupt can turn a completed run into a
            // cancelled one). Emit a corrective event only when it differs.
            if let Some((status, text)) = terminal {
                let status = status_str(status);
                progress.finish_if_changed(
                    status,
                    finish_reason(status, text.as_deref().unwrap_or_default()),
                );
            }
            changed.send_modify(|version| *version += 1);
        });

        Ok(SpawnedAgent {
            name,
            session_id,
            task_id,
        })
    }

    /// Snapshot every child, in spawn order.
    pub fn list(&self) -> Vec<AgentHandle> {
        self.inner()
            .slots
            .iter()
            .map(|slot| slot.handle.clone())
            .collect()
    }

    /// Wait until every named child reaches a terminal state.
    ///
    /// An empty list means "every child known when the wait starts". Names the
    /// runtime does not know are ignored, and a timeout returns the current
    /// snapshot instead of failing: waiting is best effort, not a promise.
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

    /// Deliver another user message to a running child.
    ///
    /// The message is answered in the child's next turn, in the child's own
    /// session. A child that already reached a terminal state, or a name that
    /// was never spawned, is [`TeamError::UnknownAgent`].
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

    /// Stop one child and wait up to two seconds for its terminal state.
    ///
    /// A child that already finished is left alone; an unknown name is
    /// [`TeamError::UnknownAgent`].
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

    /// Build one model-facing tool bound to this runtime.
    pub fn tool(self: &Arc<Self>, kind: ToolKind) -> Arc<dyn Tool> {
        Arc::new(RuntimeTool {
            runtime: Arc::clone(self),
            kind,
        })
    }

    /// Build every model-facing tool, in registration order.
    pub fn tools(self: &Arc<Self>) -> Vec<Arc<dyn Tool>> {
        ToolKind::ALL.iter().map(|kind| self.tool(*kind)).collect()
    }

    /// Record the terminal states this observation is the first to see.
    ///
    /// A background child outlives the call that spawned it, so its terminal
    /// state can only be written while some later tool call is still open.
    /// Returning the effects from `wait_agent` / `list_agents` keeps the log
    /// honest: the event time is the observation time, and each transition is
    /// reported exactly once.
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

    /// Snapshot the named children, or all of them when `names` is empty.
    fn snapshot(&self, names: &[String]) -> Vec<AgentHandle> {
        self.inner()
            .slots
            .iter()
            .filter(|slot| names.is_empty() || names.contains(&slot.handle.name))
            .map(|slot| slot.handle.clone())
            .collect()
    }

    /// Lock the registry, recovering from a poisoned mutex.
    fn inner(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }
}

/// Lock a registry mutex, treating poisoning as an unrelated failure.
fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Copy a finished child's outcome into its public handle.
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

/// Keep text that carries information; a blank final message becomes `None`.
fn non_empty(text: String) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// The wire name of a run status, matching the `task.state` vocabulary.
fn status_str(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

/// Collapse whitespace and keep at most `limit` characters.
fn summarize(text: &str, limit: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

/// A short, single-line title for a spawned task.
fn title_of(prompt: &str) -> String {
    summarize(prompt, 40)
}

/// One line per agent for the `list_agents` and `wait_agent` results.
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

/// Join handles into the multi-line text the tools return.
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

/// Which runtime capability a [`RuntimeTool`] exposes to a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    /// Start a child and return immediately.
    SpawnAgent,
    /// Wait for named children to reach a terminal state.
    WaitAgent,
    /// Snapshot every child the runtime knows.
    ListAgents,
    /// Hand a running child another user message.
    SendMessage,
    /// Stop one child.
    InterruptAgent,
}

impl ToolKind {
    /// Every tool the runtime can hand to a model, in registration order.
    pub const ALL: [ToolKind; 5] = [
        ToolKind::SpawnAgent,
        ToolKind::WaitAgent,
        ToolKind::ListAgents,
        ToolKind::SendMessage,
        ToolKind::InterruptAgent,
    ];

    /// The exact tool name a model sees.
    pub fn tool_name(self) -> &'static str {
        match self {
            ToolKind::SpawnAgent => "spawn_agent",
            ToolKind::WaitAgent => "wait_agent",
            ToolKind::ListAgents => "list_agents",
            ToolKind::SendMessage => "send_message",
            ToolKind::InterruptAgent => "interrupt_agent",
        }
    }

    /// What the tool does, for the model.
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

    /// JSON schema of the tool arguments.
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

/// One model-facing tool backed by a shared [`TeamRuntime`].
struct RuntimeTool {
    runtime: Arc<TeamRuntime>,
    kind: ToolKind,
}

impl RuntimeTool {
    /// Parse a required, non-blank string argument.
    fn required<'a>(args: &'a Value, key: &str) -> ToolResult<&'a str> {
        args.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                ToolError::InvalidArgs(format!("{key} is required and must not be blank"))
            })
    }

    /// Parse the optional agent list of `wait_agent`.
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

    /// `spawn_agent`: start a child and report its name right away.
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
                // The terminal state cannot be written from here: this call is
                // over long before the child finishes. Only "running" is true
                // now, and later calls report the rest as text.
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

    /// `wait_agent`: block for a bounded time, then report every named child.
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

    /// `list_agents`: a snapshot, never a wait.
    fn list_agents(&self) -> ToolOutcome {
        let handles = self.runtime.list();
        self.with_terminal_effects(ToolOutcome::ok(format_handles(&handles)), &handles)
    }

    /// Attach the `task.state` effects for terminal states seen for the first time.
    fn with_terminal_effects(&self, outcome: ToolOutcome, handles: &[AgentHandle]) -> ToolOutcome {
        let mut outcome = outcome;
        for (kind, data) in self.runtime.observe_terminal(handles) {
            outcome = outcome.with_effect(kind, data);
        }
        outcome
    }

    /// `send_message`: queue another user message for a running child.
    async fn send_message(&self, args: Value) -> ToolResult<ToolOutcome> {
        let agent = Self::required(&args, "agent")?;
        let message = Self::required(&args, "message")?;
        match self.runtime.send(agent, message.trim()).await {
            Ok(()) => Ok(ToolOutcome::ok(format!("sent a message to {agent}"))),
            Err(err) => Ok(ToolOutcome::error(err.to_string())),
        }
    }

    /// `interrupt_agent`: stop one child and wait for it to settle.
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
