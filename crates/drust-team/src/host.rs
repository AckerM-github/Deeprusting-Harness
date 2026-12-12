//! The host that owns everything subagents share.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use drust_agent::{AgentLoop, ApprovalPolicy, RunHooks};
use drust_core::{now_ms, SessionId};
use drust_llm::LlmProvider;
use drust_sandbox::Sandbox;
use drust_session::{Origin, SessionHeader, SessionWriter};
use drust_tools::{Registry, Tool};

use crate::{ParentInfo, Result, SubagentOutcome, SubagentSpec, SubagentTool, TeamError};

/// Preset id recorded on every subagent session.
const SUBAGENT_PRESET: &str = "standard";

/// Maximum delegation depth used when the caller does not override it.
const DEFAULT_MAX_DEPTH: u32 = 2;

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

    /// The shared body of `run` and `spawn`, with an optional cancel flag.
    async fn spawn_inner(
        &self,
        parent: &ParentInfo,
        spec: SubagentSpec,
        cancel: Option<Arc<AtomicBool>>,
    ) -> (Option<SessionId>, Result<SubagentOutcome>) {
        // Refuse before touching the filesystem: exceeding the depth limit
        // must not leave a session behind.
        if parent.depth >= self.max_depth {
            return (
                None,
                Err(TeamError::DepthExceeded {
                    max: self.max_depth,
                }),
            );
        }
        // A cancelled parent must not create a child session either.
        if let Some(flag) = &cancel {
            if flag.load(Ordering::SeqCst) {
                return (None, Err(TeamError::Cancelled));
            }
        }
        if let Err(err) = std::fs::create_dir_all(&self.sessions_dir) {
            return (None, Err(TeamError::Io(err)));
        }

        let SubagentSpec {
            prompt,
            system,
            model,
            limits,
        } = spec;
        let session_id = SessionId::new();
        let header = SessionHeader::child(
            session_id.clone(),
            now_ms(),
            parent.cwd.display().to_string(),
            SUBAGENT_PRESET,
            parent.session_id.clone(),
            Origin::Subagent,
            parent.depth + 1,
        );
        let mut writer = match SessionWriter::create(&self.sessions_dir, header) {
            Ok(writer) => writer,
            Err(err) => return (None, Err(TeamError::Session(err))),
        };
        tracing::debug!(
            session = %session_id,
            parent = %parent.session_id,
            depth = parent.depth + 1,
            "spawned subagent session"
        );

        let model = model.unwrap_or_else(|| self.model.clone());
        let mut agent = AgentLoop::new(self.provider.clone(), model, self.tools.clone())
            .with_system(system)
            .with_limits(limits);
        if let Some(hooks) = &self.hooks {
            agent = agent.with_hooks(Arc::clone(hooks));
        }
        if let Some(sandbox) = &self.sandbox {
            agent = agent.with_sandbox(Arc::clone(sandbox));
        }
        if let Some(policy) = &self.approval {
            agent = agent.with_approval(policy.clone());
        }

        let child_cancel = agent.cancel_handle();
        let run = match &cancel {
            None => agent.run(&mut writer, &prompt).await,
            Some(flag) => {
                let future = agent.run(&mut writer, &prompt);
                tokio::pin!(future);
                loop {
                    tokio::select! {
                        result = &mut future => break result,
                        () = tokio::time::sleep(Duration::from_millis(100)) => {
                            if flag.load(Ordering::SeqCst) {
                                child_cancel.store(true, Ordering::SeqCst);
                            }
                        }
                    }
                }
            }
        };

        match run {
            Ok(result) => (
                Some(session_id.clone()),
                Ok(SubagentOutcome {
                    session_id,
                    run_id: result.run_id,
                    status: result.status,
                    text: result.final_text,
                    steps: result.steps,
                    tool_calls: result.tool_calls,
                    input_tokens: result.usage.input_tokens,
                    output_tokens: result.usage.output_tokens,
                }),
            ),
            Err(err) => (Some(session_id), Err(TeamError::Agent(err))),
        }
    }
}
