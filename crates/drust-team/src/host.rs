//! The host that owns everything subagents share.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use drust_agent::{AgentLoop, ApprovalPolicy, ApprovalRequest, ContextPlan, RunHooks, RunResult};
use drust_core::{now_ms, CallId, Message, RunId, SessionId};
use drust_llm::{LlmProvider, ModelReply};
use drust_sandbox::Sandbox;
use drust_session::{Origin, RunStatus, SessionHeader, SessionWriter};
use drust_tools::{Registry, Tool, ToolOutcome};
use tokio::sync::mpsc;

use crate::{ParentInfo, Result, SubagentOutcome, SubagentSpec, SubagentTool, TeamError};

/// Builds the hook sink for one child session.
///
/// A telemetry sink is bound to a single session (it carries the session id and
/// per-run state), so children cannot share one instance. A host given this
/// factory asks it for fresh hooks every time it starts a child loop, passing
/// the child's own session id.
pub type HooksFactory = Arc<dyn Fn(&SessionId) -> Arc<dyn RunHooks> + Send + Sync>;

/// Preset id recorded on every subagent session.
const SUBAGENT_PRESET: &str = "standard";

/// Maximum delegation depth used when the caller does not override it.
const DEFAULT_MAX_DEPTH: u32 = 2;

/// How long a child that was handed an inbox keeps waiting for a follow-up
/// message after a completed turn.
///
/// The grace period is short on purpose: a child that nobody talks to must
/// still reach its terminal state promptly, while a caller that sends a
/// message right after spawning still lands in the child's next turn.
const FOLLOW_UP_GRACE: Duration = Duration::from_millis(50);

/// Everything children share: a provider, a default model, a tool set, and the
/// directory their session logs are created in.
///
/// A host is cheap to wrap in an `Arc` and is meant to be shared by every
/// delegation from the same process.
pub struct SubagentHost {
    provider: Arc<dyn LlmProvider>,
    model: String,
    tools: Registry,
    sessions_dir: PathBuf,
    max_depth: u32,
    hooks: Option<Arc<dyn RunHooks>>,
    hooks_factory: Option<HooksFactory>,
    sandbox: Option<Arc<dyn Sandbox>>,
    approval: Option<ApprovalPolicy>,
}

impl SubagentHost {
    /// Build a host around a provider, a default model, a tool set, and the
    /// sessions directory child logs are written to.
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        model: impl Into<String>,
        tools: Registry,
        sessions_dir: PathBuf,
    ) -> Self {
        Self {
            provider,
            model: model.into(),
            tools,
            sessions_dir,
            max_depth: DEFAULT_MAX_DEPTH,
            hooks: None,
            hooks_factory: None,
            sandbox: None,
            approval: None,
        }
    }

    /// Set the deepest delegation depth allowed; defaults to 2.
    pub fn with_max_depth(mut self, max_depth: u32) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Observe every child run through the caller's hook sink.
    pub fn with_hooks(mut self, hooks: Arc<dyn RunHooks>) -> Self {
        self.hooks = Some(hooks);
        self
    }

    /// Observe every child run through hooks built for that child's session.
    ///
    /// Unlike [`SubagentHost::with_hooks`], which shares one sink across all
    /// children, the factory is invoked once per child loop with the child's
    /// session id. When both are set the factory wins, so a per-session sink is
    /// never silently bypassed.
    pub fn with_hooks_factory(mut self, factory: HooksFactory) -> Self {
        self.hooks_factory = Some(factory);
        self
    }

    /// Run every child under the same OS sandbox as its parent.
    ///
    /// Without this a child would be unconfined even when the parent was
    /// started with a restrictive sandbox mode.
    pub fn with_sandbox(mut self, sandbox: Arc<dyn Sandbox>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// Give every child the same approval policy as its parent.
    pub fn with_approval(mut self, policy: ApprovalPolicy) -> Self {
        self.approval = Some(policy);
        self
    }

    /// The `subagent` tool for a host's own model, spawning children under
    /// `parent`.
    pub fn tool(self: &Arc<Self>, parent: ParentInfo) -> Arc<dyn Tool> {
        Arc::new(SubagentTool::new(Arc::clone(self), parent))
    }

    /// The `team` tool: fan several children out in one call.
    pub fn team_tool(self: &Arc<Self>, parent: ParentInfo) -> Arc<dyn Tool> {
        Arc::new(crate::TeamTool::new(Arc::clone(self), parent))
    }

    /// Spawn one subagent, run it to completion, and return what it produced.
    ///
    /// The child gets a brand-new session file; the parent's log is never
    /// touched. When `spec.model` is `None` the host's model is used.
    pub async fn run(&self, parent: &ParentInfo, spec: SubagentSpec) -> Result<SubagentOutcome> {
        self.spawn(parent, spec).await.1
    }

    /// Like [`SubagentHost::run`], but stop the child once `cancel` flips.
    ///
    /// The parent turn's cancel flag is polled every 100 ms; the child gets
    /// its own cancel handle, so it stops the same way a user stop does.
    pub async fn run_cancellable(
        &self,
        parent: &ParentInfo,
        spec: SubagentSpec,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<SubagentOutcome> {
        self.spawn_inner(parent, spec, cancel).await.1
    }

    /// Refuse a child before it touches the filesystem when the delegation
    /// tree is already at its configured maximum depth.
    ///
    /// The asynchronous runtime calls this before allocating a session id, so
    /// a refused spawn cannot leave an empty log or a registry row behind.
    pub(crate) fn ensure_depth(&self, parent: &ParentInfo) -> Result<()> {
        if parent.depth >= self.max_depth {
            return Err(TeamError::DepthExceeded {
                max: self.max_depth,
            });
        }
        Ok(())
    }

    /// Like [`SubagentHost::spawn`], but stop the child once `cancel` flips.
    pub(crate) async fn spawn_cancellable(
        &self,
        parent: &ParentInfo,
        spec: SubagentSpec,
        cancel: Option<Arc<AtomicBool>>,
    ) -> (Option<SessionId>, Result<SubagentOutcome>) {
        self.spawn_inner(parent, spec, cancel).await
    }

    /// Spawn a child and report its session id alongside the result.
    ///
    /// The id is `Some` once the child log exists, so a tool failure message
    /// can point at the log even when the run itself failed.
    pub(crate) async fn spawn(
        &self,
        parent: &ParentInfo,
        spec: SubagentSpec,
    ) -> (Option<SessionId>, Result<SubagentOutcome>) {
        self.spawn_inner(parent, spec, None).await
    }

    /// Launch a child the caller already named and registered.
    ///
    /// The asynchronous runtime owns the session id, the cancel flag, and the
    /// message inbox, so it can list and address the child before this future
    /// even starts. The log is created here; a flag that flipped before the
    /// first turn refuses the launch with [`TeamError::Cancelled`].
    pub(crate) async fn spawn_interactive(
        &self,
        session_id: SessionId,
        parent: &ParentInfo,
        spec: SubagentSpec,
        cancel: Arc<AtomicBool>,
        inbox: mpsc::Receiver<String>,
        progress: Option<Arc<dyn RunHooks>>,
    ) -> Result<SubagentOutcome> {
        if cancel.load(Ordering::SeqCst) {
            return Err(TeamError::Cancelled);
        }
        self.prepare_sessions_dir()?;
        let writer = self.open_session(session_id, parent)?;
        self.run_turns(writer, spec, Some(cancel), Some(inbox), progress)
            .await
    }

    /// The shared body of `run` and `spawn`, with an optional cancel flag.
    async fn spawn_inner(
        &self,
        parent: &ParentInfo,
        spec: SubagentSpec,
        cancel: Option<Arc<AtomicBool>>,
    ) -> (Option<SessionId>, Result<SubagentOutcome>) {
        // Refuse before touching the filesystem: exceeding the depth limit
        // must not leave a session behind.
        if let Err(err) = self.ensure_depth(parent) {
            return (None, Err(err));
        }
        // A cancelled parent must not create a child session either.
        if let Some(flag) = &cancel {
            if flag.load(Ordering::SeqCst) {
                return (None, Err(TeamError::Cancelled));
            }
        }
        if let Err(err) = self.prepare_sessions_dir() {
            return (None, Err(err));
        }

        let session_id = SessionId::new();
        let writer = match self.open_session(session_id.clone(), parent) {
            Ok(writer) => writer,
            Err(err) => return (None, Err(err)),
        };
        match self.run_turns(writer, spec, cancel, None, None).await {
            Ok(outcome) => (Some(outcome.session_id.clone()), Ok(outcome)),
            Err(err) => (Some(session_id), Err(err)),
        }
    }

    /// Make sure the shared sessions directory exists.
    fn prepare_sessions_dir(&self) -> Result<()> {
        std::fs::create_dir_all(&self.sessions_dir).map_err(TeamError::Io)
    }

    /// Create the child session log for a session id the caller picked.
    fn open_session(&self, session_id: SessionId, parent: &ParentInfo) -> Result<SessionWriter> {
        let header = SessionHeader::child(
            session_id.clone(),
            now_ms(),
            parent.cwd.display().to_string(),
            SUBAGENT_PRESET,
            parent.session_id.clone(),
            Origin::Subagent,
            parent.depth + 1,
        );
        let writer =
            SessionWriter::create(&self.sessions_dir, header).map_err(TeamError::Session)?;
        tracing::debug!(
            session = %session_id,
            parent = %parent.session_id,
            depth = parent.depth + 1,
            "spawned subagent session"
        );
        Ok(writer)
    }

    /// Hooks for one child session: the host's own sinks plus an optional extra.
    ///
    /// A factory builds one sink per child session; the shared sink is the
    /// fallback only, and the factory takes precedence when both are set. An
    /// extra sink (a progress channel, for instance) is fanned out next to
    /// whatever the host already observes, never in place of it.
    fn compose_hooks(
        &self,
        session_id: &SessionId,
        extra: Option<Arc<dyn RunHooks>>,
    ) -> Option<Arc<dyn RunHooks>> {
        let base = match &self.hooks_factory {
            Some(factory) => Some(factory(session_id)),
            None => self.hooks.clone(),
        };
        match (base, extra) {
            (None, None) => None,
            (Some(hooks), None) | (None, Some(hooks)) => Some(hooks),
            (Some(base), Some(extra)) => Some(Arc::new(HookFanout {
                sinks: vec![base, extra],
            })),
        }
    }

    /// Drive one child session through its turns.
    ///
    /// A child with an inbox keeps running while messages arrive; each message
    /// becomes a new user turn in the same log. A child without one stops
    /// after the first turn, which is exactly the blocking behaviour the
    /// `subagent` and `team` tools rely on.
    async fn run_turns(
        &self,
        mut writer: SessionWriter,
        spec: SubagentSpec,
        cancel: Option<Arc<AtomicBool>>,
        mut inbox: Option<mpsc::Receiver<String>>,
        progress: Option<Arc<dyn RunHooks>>,
    ) -> Result<SubagentOutcome> {
        let session_id = writer.session_id().clone();
        let SubagentSpec {
            prompt,
            system,
            model,
            limits,
        } = spec;
        let model = model.unwrap_or_else(|| self.model.clone());
        let mut agent = AgentLoop::new(self.provider.clone(), model, self.tools.clone())
            .with_system(system)
            .with_limits(limits);
        let hooks = self.compose_hooks(&session_id, progress);
        if let Some(hooks) = hooks {
            agent = agent.with_hooks(hooks);
        }
        if let Some(sandbox) = &self.sandbox {
            agent = agent.with_sandbox(Arc::clone(sandbox));
        }
        if let Some(policy) = &self.approval {
            agent = agent.with_approval(policy.clone());
        }

        let child_cancel = agent.cancel_handle();
        let mut prompt = prompt;
        let mut steps = 0u32;
        let mut tool_calls = 0u32;
        let mut input_tokens = 0u64;
        let mut output_tokens = 0u64;
        let mut last: Option<RunResult> = None;
        loop {
            // Never start another turn for a child that was already stopped.
            if let Some(flag) = &cancel {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
            }
            let run =
                Self::run_child_turn(&agent, &mut writer, &prompt, &child_cancel, cancel.as_ref())
                    .await?;
            steps = steps.saturating_add(run.steps);
            tool_calls = tool_calls.saturating_add(run.tool_calls);
            input_tokens = input_tokens.saturating_add(run.usage.input_tokens);
            output_tokens = output_tokens.saturating_add(run.usage.output_tokens);
            let completed = run.status == RunStatus::Completed;
            last = Some(run);
            if !completed {
                break;
            }
            let Some(receiver) = inbox.as_mut() else {
                break;
            };
            match Self::next_message(receiver, cancel.as_ref()).await {
                Some(message) => prompt = message,
                None => break,
            }
        }

        let Some(last) = last else {
            // Cancelled before the first turn started: no run happened at all.
            return Err(TeamError::Cancelled);
        };
        // A completed last turn still reads as cancelled when the caller
        // stopped the child while it was waiting for the next message.
        let stopped = cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst));
        let status = if stopped && last.status == RunStatus::Completed {
            RunStatus::Cancelled
        } else {
            last.status
        };
        Ok(SubagentOutcome {
            session_id,
            run_id: last.run_id,
            status,
            text: last.final_text,
            steps,
            tool_calls,
            input_tokens,
            output_tokens,
        })
    }

    /// Run one turn of `agent`, stopping it once the parent turn is cancelled.
    ///
    /// The child gets its own cancel handle, so it stops the same way a user
    /// stop does; the caller's flag is polled every 100 ms.
    async fn run_child_turn(
        agent: &AgentLoop,
        writer: &mut SessionWriter,
        prompt: &str,
        child_cancel: &Arc<AtomicBool>,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> drust_agent::Result<RunResult> {
        let Some(flag) = cancel else {
            return agent.run(writer, prompt).await;
        };
        let future = agent.run(writer, prompt);
        tokio::pin!(future);
        loop {
            tokio::select! {
                result = &mut future => return result,
                () = tokio::time::sleep(Duration::from_millis(100)) => {
                    if flag.load(Ordering::SeqCst) {
                        child_cancel.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
    }

    /// Wait briefly for a follow-up message, returning `None` when none
    /// arrives or the child is asked to stop.
    async fn next_message(
        receiver: &mut mpsc::Receiver<String>,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Option<String> {
        let deadline = tokio::time::Instant::now() + FOLLOW_UP_GRACE;
        loop {
            if let Some(flag) = cancel {
                if flag.load(Ordering::SeqCst) {
                    return None;
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            let wait = (deadline - now).min(Duration::from_millis(20));
            tokio::select! {
                message = receiver.recv() => return message,
                () = tokio::time::sleep(wait) => {}
            }
        }
    }
}

/// Fans one run's hook callbacks out to several sinks.
///
/// Progress must not replace the telemetry a child already has, and this crate
/// cannot reuse the headless fanout without depending on it, so this is the
/// crate-internal equivalent.
struct HookFanout {
    sinks: Vec<Arc<dyn RunHooks>>,
}

impl RunHooks for HookFanout {
    fn run_started(&self, run: &RunId) {
        for sink in &self.sinks {
            sink.run_started(run);
        }
    }

    fn step_started(&self, step: u32) {
        for sink in &self.sinks {
            sink.step_started(step);
        }
    }

    fn text_delta(&self, delta: &str) {
        for sink in &self.sinks {
            sink.text_delta(delta);
        }
    }

    fn reasoning_delta(&self, delta: &str) {
        for sink in &self.sinks {
            sink.reasoning_delta(delta);
        }
    }

    fn assistant_message(&self, message: &Message) {
        for sink in &self.sinks {
            sink.assistant_message(message);
        }
    }

    fn model_call_finished(
        &self,
        step: u32,
        duration_ms: u64,
        request: &ContextPlan,
        reply: &ModelReply,
    ) {
        for sink in &self.sinks {
            sink.model_call_finished(step, duration_ms, request, reply);
        }
    }

    fn tool_call_started(&self, call: &CallId, name: &str, arguments: &str) {
        for sink in &self.sinks {
            sink.tool_call_started(call, name, arguments);
        }
    }

    fn tool_call_finished(
        &self,
        call: &CallId,
        name: &str,
        arguments: &str,
        outcome: &ToolOutcome,
        duration_ms: u64,
    ) {
        for sink in &self.sinks {
            sink.tool_call_finished(call, name, arguments, outcome, duration_ms);
        }
    }

    fn approval_requested(&self, request: &ApprovalRequest) {
        for sink in &self.sinks {
            sink.approval_requested(request);
        }
    }

    fn compacted(&self, id: &str, covered: usize, summary_tokens: u64) {
        for sink in &self.sinks {
            sink.compacted(id, covered, summary_tokens);
        }
    }

    fn run_finished(&self, status: RunStatus, text: &str) {
        for sink in &self.sinks {
            sink.run_finished(status, text);
        }
    }
}
