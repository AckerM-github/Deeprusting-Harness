//! Agent 抽象与装配工厂：循环本身也是可替换的能力。
//!
//! 负责：定义 `Agent` trait（run / resume / cancel）、装配一个循环需要的声明
//! `AgentSpec`，以及默认实现工厂 `AgentLoopFactory`。不负责：选择哪个实现
//! （由 runtime 的插件行/工厂在装配期决定）与保存任何运行时状态。
//!
//! 关键不变量：生产默认只有 `AgentLoop` 一套实现；替换发生在编译期/装配期，
//! 不做运行中热换。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use async_trait::async_trait;
use drust_llm::LlmProvider;
use drust_sandbox::Sandbox;
use drust_session::SessionWriter;
use drust_tools::Registry;

use crate::approval::ApprovalPolicy;
use crate::budget::BudgetLimits;
use crate::compact::{CompactionPolicy, PrunePolicy};
use crate::error::Result;
use crate::events::EventBus;
use crate::executor::ToolExecutor;
use crate::hooks::RunHooks;
use crate::interceptor::InterceptorRegistry;
use crate::question::QuestionAsker;
use crate::runner::{AgentLoop, RunResult};
use crate::title::TitlePolicy;

/// 一个可运行的 agent 循环：驱动会话日志往前推进。
#[async_trait]
pub trait Agent: Send + Sync {
    /// 在 writer 背后的会话上跑一个 turn。
    async fn run(&self, writer: &mut SessionWriter, prompt: &str) -> Result<RunResult>;

    /// 续跑日志里仍未结束的 run。
    async fn resume(&self, writer: &mut SessionWriter) -> Result<RunResult>;

    /// 别的任务可以翻转它以停止当前 run 的句柄。
    fn cancel_handle(&self) -> Arc<AtomicBool>;

    /// 请求当前 run 在下一个安全边界停下。
    fn cancel(&self);
}

/// 装配一个 agent 所需的全部能力与参数；未设置的项取循环默认值。
///
/// 宿主（runtime-agent 插件、子代理宿主、评测）用声明式 spec 描述循环，
/// 再由 [AgentFactory] 构造具体实现，因此不必知道实现类型。
#[derive(Clone)]
pub struct AgentSpec {
    /// 模型 provider。
    pub provider: Arc<dyn LlmProvider>,
    /// 模型 id。
    pub model: String,
    /// 工具注册表。
    pub tools: Registry,
    /// 系统提示；`None` 表示不带。
    pub system: Option<String>,
    /// 预算上限。
    pub limits: BudgetLimits,
    /// 观察者 hooks。
    pub hooks: Option<Arc<dyn RunHooks>>,
    /// 工具调用的 OS 级沙箱。
    pub sandbox: Option<Arc<dyn Sandbox>>,
    /// 审批策略；`None` 取循环默认（Allow）。
    pub approval: Option<ApprovalPolicy>,
    /// 工具调用策略总线。
    pub event_bus: Option<Arc<EventBus>>,
    /// 上下文压缩策略。
    pub compaction: Option<CompactionPolicy>,
    /// 工具结果剪裁策略；`None` 取默认阈值。
    pub prune: Option<PrunePolicy>,
    /// 自动标题策略。
    pub auto_title: Option<TitlePolicy>,
    /// 每轮易变上下文。
    pub turn_context: Option<String>,
    /// 是否以计划模式开始。
    pub plan_mode: bool,
    /// 谁回答 `ask_user_question`。
    pub question_asker: Option<Arc<dyn QuestionAsker>>,
    /// 工具执行器；`None` 用内置执行器。
    pub executor: Option<Arc<dyn ToolExecutor>>,
    /// 循环内拦截链；`None` 表示没有拦截器。每轮 run 开头快照一次。
    pub interceptors: Option<Arc<InterceptorRegistry>>,
}

impl AgentSpec {
    /// 以 provider、模型与工具创建最小 spec，其余项取默认值。
    pub fn new(provider: Arc<dyn LlmProvider>, model: impl Into<String>, tools: Registry) -> Self {
        Self {
            provider,
            model: model.into(),
            tools,
            system: None,
            limits: BudgetLimits::default(),
            hooks: None,
            sandbox: None,
            approval: None,
            event_bus: None,
            compaction: None,
            prune: None,
            auto_title: None,
            turn_context: None,
            plan_mode: false,
            question_asker: None,
            executor: None,
            interceptors: None,
        }
    }
}

/// agent 实现的构造器：编译期/装配期选定的具体循环由它产出。
pub trait AgentFactory: Send + Sync {
    /// 按 spec 构造一个 agent 实现。
    fn build(&self, spec: AgentSpec) -> Arc<dyn Agent>;
}

/// 生产默认实现：构造 [AgentLoop]。
///
/// 这是唯一的生产循环实现；测试或替代实现注册另一个 [AgentFactory] 即可在
/// 装配期替换它，不需要改 runtime / headless 的业务分支。
#[derive(Debug, Default, Clone, Copy)]
pub struct AgentLoopFactory;

impl AgentFactory for AgentLoopFactory {
    fn build(&self, spec: AgentSpec) -> Arc<dyn Agent> {
        let mut agent = AgentLoop::new(spec.provider, spec.model, spec.tools)
            .with_system(spec.system)
            .with_limits(spec.limits)
            .with_turn_context(spec.turn_context.unwrap_or_default())
            .with_approval(spec.approval.unwrap_or_default())
            .with_prune_policy(spec.prune.unwrap_or_default());
        if let Some(hooks) = spec.hooks {
            agent = agent.with_hooks(hooks);
        }
        if let Some(bus) = spec.event_bus {
            agent = agent.with_event_bus(bus);
        }
        if spec.plan_mode {
            agent = agent.with_plan_mode(true);
        }
        if let Some(policy) = spec.compaction {
            agent = agent.with_compaction(policy);
        }
        if let Some(title) = spec.auto_title {
            agent = agent.with_auto_title(title);
        }
        if let Some(sandbox) = spec.sandbox {
            agent = agent.with_sandbox(sandbox);
        }
        if let Some(asker) = spec.question_asker {
            agent = agent.with_question_asker(asker);
        }
        if let Some(executor) = spec.executor {
            agent = agent.with_executor(executor);
        }
        if let Some(interceptors) = spec.interceptors {
            agent = agent.with_interceptors(interceptors);
        }
        Arc::new(agent)
    }
}

#[async_trait]
impl Agent for AgentLoop {
    async fn run(&self, writer: &mut SessionWriter, prompt: &str) -> Result<RunResult> {
        AgentLoop::run(self, writer, prompt).await
    }

    async fn resume(&self, writer: &mut SessionWriter) -> Result<RunResult> {
        AgentLoop::resume(self, writer).await
    }

    fn cancel_handle(&self) -> Arc<AtomicBool> {
        AgentLoop::cancel_handle(self)
    }

    fn cancel(&self) {
        AgentLoop::cancel(self);
    }
}
