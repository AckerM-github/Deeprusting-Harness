//! 子代理共享依赖的宿主：provider、模型、工具集、日志目录与沙箱/审批策略。
//!
//! host 负责建子会话、驱动子 run 的轮次，并把子代理的终态汇总成
//! [`SubagentOutcome`]；它不写父会话日志（父日志只由上层工具产生效果后落盘），
//! 也不决定子代理何时启动（那是工具或 [`crate::TeamRuntime`] 的事）。
//! 关键不变量：深度超限或父 turn 已取消时，连会话文件都不会创建。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use drust_agent::{
    Agent, AgentFactory, AgentLoopFactory, AgentSpec, ApprovalPolicy, ApprovalRequest, ContextPlan,
    EventBus, InterceptorRegistry, RunHooks, RunResult,
};
use drust_core::{now_ms, CallId, Message, RunId, SessionId};
use drust_llm::{LlmProvider, ModelReply};
use drust_sandbox::Sandbox;
use drust_session::{Origin, RunStatus, SessionHeader, SessionWriter};
use drust_tools::{Registry, Tool, ToolOutcome};
use tokio::sync::mpsc;

use crate::{ParentInfo, Result, SubagentOutcome, SubagentSpec, SubagentTool, TeamError};

/// 为单个子会话构造 hooks 接收端的工厂。
///
/// telemetry 接收端绑定到唯一会话（它带 session id 与每次 run 的状态），
/// 所以子会话之间不能复用同一个实例；host 每启动一个子循环就拿子会话自己的
/// session id 向该工厂要一份新 hooks。
pub type HooksFactory = Arc<dyn Fn(&SessionId) -> Arc<dyn RunHooks> + Send + Sync>;

/// 每个子代理会话都会记录的预设 id。
const SUBAGENT_PRESET: &str = "standard";

/// 调用方不覆盖时使用的最大委派深度。
const DEFAULT_MAX_DEPTH: u32 = 2;

/// 带 inbox 的子代理在完成一轮后，继续等待后续消息的宽限时长（毫秒级）。
///
/// 故意取得很短：没人说话的子代理必须及时进入终态，而刚 spawn 完就
/// 发消息的调用方仍能落进子代理的下一轮。
const FOLLOW_UP_GRACE: Duration = Duration::from_millis(50);

/// 子代理共享的一切：provider、默认模型、工具集，以及会话日志所在目录。
///
/// host 适合包在 `Arc` 里由同进程的所有委派共享；它本身不可变（构造后
/// 不再修改配置），可变状态只存在于各子会话自己的日志与运行时注册表里。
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
    event_bus: Option<Arc<EventBus>>,
    /// 子循环的实现工厂；默认生产唯一实现，装配期可由 runtime 注入替代实现。
    agent_factory: Arc<dyn AgentFactory>,
    /// 子循环继承的拦截链注册表；`None` 表示不挂拦截器。
    interceptors: Option<Arc<InterceptorRegistry>>,
}

impl SubagentHost {
    /// 用 provider、默认模型、工具集和子会话日志目录构造 host。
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
            event_bus: None,
            agent_factory: Arc::new(AgentLoopFactory),
            interceptors: None,
        }
    }

    /// 指定子循环的实现工厂；不设置时用生产默认的 [AgentLoopFactory]。
    pub fn with_agent_factory(mut self, factory: Arc<dyn AgentFactory>) -> Self {
        self.agent_factory = factory;
        self
    }

    /// 让子循环继承父会话的拦截链（策略/脱敏拦截不能靠委派绕过）。
    pub fn with_interceptors(mut self, registry: Arc<InterceptorRegistry>) -> Self {
        self.interceptors = Some(registry);
        self
    }

    /// 设置允许的最大委派深度，默认 2。
    pub fn with_max_depth(mut self, max_depth: u32) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// 用调用方的 hooks 接收端观察每个子 run。
    pub fn with_hooks(mut self, hooks: Arc<dyn RunHooks>) -> Self {
        self.hooks = Some(hooks);
        self
    }

    /// 用按子会话构造的 hooks 观察每个子 run。
    ///
    /// [`SubagentHost::with_hooks`] 让所有子代理共用一个接收端；工厂则按子会话
    /// 调一次并传入子会话 id。两者都设置时工厂优先，避免按会话的接收端被静默绕过。
    pub fn with_hooks_factory(mut self, factory: HooksFactory) -> Self {
        self.hooks_factory = Some(factory);
        self
    }

    /// 让每个子代理跑在与其父会话相同的 OS 沙箱里。
    ///
    /// 不设置的话，即使父会话以受限沙箱模式启动，子代理也不受约束。
    pub fn with_sandbox(mut self, sandbox: Arc<dyn Sandbox>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// 让每个子代理使用与父会话相同的审批策略。
    pub fn with_approval(mut self, policy: ApprovalPolicy) -> Self {
        self.approval = Some(policy);
        self
    }

    /// 让子代理的工具调用也经过父会话的策略总线。
    ///
    /// 子会话 id 会写进 [`drust_agent::ToolCallEvent::session`]，handler 可以据此
    /// 区分父会话与子代理；不设置时子代理不受父会话的 hook 约束（默认行为）。
    pub fn with_event_bus(mut self, bus: Arc<EventBus>) -> Self {
        self.event_bus = Some(bus);
        self
    }

    /// 构造 `subagent` 工具：用 host 自己的模型，在 `parent` 下 spawn 子代理。
    pub fn tool(self: &Arc<Self>, parent: ParentInfo) -> Arc<dyn Tool> {
        Arc::new(SubagentTool::new(Arc::clone(self), parent))
    }

    /// 构造 `team` 工具：一次调用扇出多个子代理。
    pub fn team_tool(self: &Arc<Self>, parent: ParentInfo) -> Arc<dyn Tool> {
        Arc::new(crate::TeamTool::new(Arc::clone(self), parent))
    }

    /// spawn 一个子代理并跑到结束，返回它的产出。
    ///
    /// 子代理会得到全新的会话文件，父会话日志不会被写入。`spec.model` 为
    /// `None` 时使用 host 的模型。
    ///
    /// # Errors
    ///
    /// 深度超限返回 [`TeamError::DepthExceeded`]；父 turn 已取消返回
    /// [`TeamError::Cancelled`]；会话目录或子会话日志失败返回
    /// [`TeamError::Io`] / [`TeamError::Session`]；子 run 失败返回
    /// [`TeamError::Agent`]。
    pub async fn run(&self, parent: &ParentInfo, spec: SubagentSpec) -> Result<SubagentOutcome> {
        self.spawn(parent, spec).await.1
    }

    /// 同 [`SubagentHost::run`]，但 `cancel` 置位后停止子代理。
    ///
    /// 父 turn 的取消旗标每 100ms 轮询一次；子代理拿到自己的取消句柄，
    /// 因此停下来的方式与用户主动停止一致。
    ///
    /// # Errors
    ///
    /// 与 [`SubagentHost::run`] 相同；取消发生在第一轮之前时返回
    /// [`TeamError::Cancelled`]。
    pub async fn run_cancellable(
        &self,
        parent: &ParentInfo,
        spec: SubagentSpec,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<SubagentOutcome> {
        self.spawn_inner(parent, spec, cancel).await.1
    }

    /// 委派树已达最大深度时，在碰文件系统之前就拒绝。
    ///
    /// 异步运行时会先分配 session id 之前调用它，因此被拒绝的 spawn 不会留下
    /// 空日志或注册表行。
    pub(crate) fn ensure_depth(&self, parent: &ParentInfo) -> Result<()> {
        if parent.depth >= self.max_depth {
            return Err(TeamError::DepthExceeded {
                max: self.max_depth,
            });
        }
        Ok(())
    }

    /// 同 [`SubagentHost::spawn`]，但 `cancel` 置位后停止子代理。
    pub(crate) async fn spawn_cancellable(
        &self,
        parent: &ParentInfo,
        spec: SubagentSpec,
        cancel: Option<Arc<AtomicBool>>,
    ) -> (Option<SessionId>, Result<SubagentOutcome>) {
        self.spawn_inner(parent, spec, cancel).await
    }

    /// spawn 一个子代理，并把子会话 id 与结果一起返回。
    ///
    /// 子会话日志一建立 id 就是 `Some`，这样即便 run 本身失败，工具的失败
    /// 信息也能指向对应日志。
    pub(crate) async fn spawn(
        &self,
        parent: &ParentInfo,
        spec: SubagentSpec,
    ) -> (Option<SessionId>, Result<SubagentOutcome>) {
        self.spawn_inner(parent, spec, None).await
    }

    /// 启动一个调用方已经命名并登记过的子代理。
    ///
    /// session id、取消旗标与消息 inbox 由异步运行时持有，所以在这个 future
    /// 开始之前运行时就能 list 到、寻址该子代理。日志在这里创建；若首个 turn
    /// 之前旗标已经置位，启动直接以 [`TeamError::Cancelled`] 拒绝。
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

    /// `run` 与 `spawn` 的共同实现，取消旗标可选。
    async fn spawn_inner(
        &self,
        parent: &ParentInfo,
        spec: SubagentSpec,
        cancel: Option<Arc<AtomicBool>>,
    ) -> (Option<SessionId>, Result<SubagentOutcome>) {
        // 先于文件系统拒绝：超过深度上限不允许留下任何会话。
        if let Err(err) = self.ensure_depth(parent) {
            return (None, Err(err));
        }
        // 已取消的父会话同样不允许创建子会话。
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

    /// 确保共享的会话目录存在。
    fn prepare_sessions_dir(&self) -> Result<()> {
        std::fs::create_dir_all(&self.sessions_dir).map_err(TeamError::Io)
    }

    /// 为调用方选定的 session id 创建子会话日志。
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

    /// 一个子会话的 hooks：host 自己的接收端，外加可选的额外接收端。
    ///
    /// 工厂给每个子会话建一个接收端；共享接收端只是兜底，两者都设时工厂优先。
    /// 额外的接收端（比如进度通道）与 host 已有的观测并排扇出，绝不替换它。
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

    /// 驱动一个子会话跑完它的各轮。
    ///
    /// 带 inbox 的子会话在有消息时继续运行，每条消息成为同一日志里的新用户
    /// turn；没有 inbox 的子会话跑完第一轮就停，这正是 `subagent` 与 `team`
    /// 工具依赖的阻塞式行为。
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
        let mut spec = AgentSpec::new(self.provider.clone(), model, self.tools.clone());
        spec.system = system;
        spec.limits = limits;
        spec.hooks = self.compose_hooks(&session_id, progress);
        spec.sandbox = self.sandbox.clone();
        spec.approval = self.approval.clone();
        // 子代理的工具调用同样受父会话策略约束：否决不执行，只写 hook.denied。
        spec.event_bus = self.event_bus.clone();
        spec.interceptors = self.interceptors.clone();
        let agent = self.agent_factory.build(spec);

        let child_cancel = agent.cancel_handle();
        let mut prompt = prompt;
        let mut steps = 0u32;
        let mut tool_calls = 0u32;
        let mut input_tokens = 0u64;
        let mut output_tokens = 0u64;
        let mut last: Option<RunResult> = None;
        loop {
            // 已被停止的子代理绝不再开新一轮。
            if let Some(flag) = &cancel {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
            }
            let run = Self::run_child_turn(
                agent.as_ref(),
                &mut writer,
                &prompt,
                &child_cancel,
                cancel.as_ref(),
            )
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
            // 第一轮开始前就被取消：实际上没有发生过任何 run。
            return Err(TeamError::Cancelled);
        };
        // 调用方在子代理等待下一条消息时停止它，最后一轮虽然 completed，
        // 整体仍应读作 cancelled。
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

    /// 跑 `agent` 的一轮，父 turn 取消时把它停掉。
    ///
    /// 子代理用自己的取消句柄，停止方式与用户主动停止一致；调用方的旗标
    /// 每 100ms 轮询一次。
    async fn run_child_turn(
        agent: &dyn Agent,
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

    /// 短暂等待后续消息；等不到或子代理被要求停止时返回 `None`。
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

/// 把一次 run 的 hooks 回调扇出到多个接收端。
///
/// 进度不能替代子代理已有的 telemetry；而本 crate 不想为了复用 headless 的
/// 同类实现而新增依赖，所以这里保留一份 crate 内部等价物。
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
