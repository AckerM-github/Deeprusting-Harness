//! 子代理：在同一进程内把任务委派给一个独立会话。
//!
//! 子代理不是伪装的工具调用：它有独立日志、上下文窗口与完整 agent 循环，
//! 只有最终文本回到调用方，因此探索不会污染父会话。本模块只做委派编排，
//! 不写父会话日志、不定义事件。[`SubagentHost`] 持有共享 provider/模型/工具集/
//! 日志目录；[`run_all`] 并发扇出，[`TeamRuntime`] 提供后台 spawn 与按名寻址。

mod error;
mod host;
mod progress;
mod runtime;
mod service;
mod team_tool;
mod tool;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use drust_agent::BudgetLimits;
use drust_core::{RunId, SessionId};
use drust_session::RunStatus;

/// 委派失败的错误类型与结果别名。
pub use error::{Result, TeamError};
/// 持有共享依赖的 host，以及按子会话构造 hooks 的工厂。
pub use host::{HooksFactory, SubagentHost};
/// 运行中子代理的实时进度事件、广播通道与 hooks 适配器。
pub use progress::{
    AgentProgress, ProgressHooks, ProgressReceiver, ProgressState, ProgressTx, PROGRESS_CAPACITY,
};
/// 后台运行时：句柄、spawn 结果与工具种类。
pub use runtime::{AgentHandle, SpawnedAgent, TeamRuntime, ToolKind};
/// 一个父会话的团队运行时服务（持有 host 与惰性创建的异步运行时）。
pub use service::TeamService;
/// 面向模型的 `team` 工具：一次调用扇出多个子代理。
pub use team_tool::TeamTool;
/// 面向模型的 `subagent` 工具：委派一个子代理并取回其最终文本。
pub use tool::SubagentTool;

/// 子代理在委派树中的位置，以调用方视角描述。
#[derive(Debug, Clone)]
pub struct ParentInfo {
    /// 调用方的会话 id，会被记成子会话的 `parent_id`。
    pub session_id: SessionId,
    /// 调用方已有的委派深度；子会话在 `depth + 1` 上运行。
    pub depth: u32,
    /// 子会话继承的工作目录。
    pub cwd: PathBuf,
}

/// 启动一个子代理的请求。
#[derive(Debug, Clone, Default)]
pub struct SubagentSpec {
    /// 启动子代理那一轮的用户提示词。
    pub prompt: String,
    /// 可选系统提示；除它之外子会话不从父会话继承任何内容。
    pub system: Option<String>,
    /// 模型 id 覆盖；`None` 表示使用 host 的默认模型。
    pub model: Option<String>,
    /// 子 run 的预算上限。
    pub limits: BudgetLimits,
}

/// 子代理结束后回传给调用方的结果。
///
/// 只有这里的文本会回到父上下文；子会话的完整记录留在它自己的日志里。
#[derive(Debug, Clone)]
pub struct SubagentOutcome {
    /// 子会话日志的会话 id。
    pub session_id: SessionId,
    /// 子会话内的 run id。
    pub run_id: RunId,
    /// 子 run 的终态。
    pub status: RunStatus,
    /// 子 run 最后一条 assistant 文本。
    pub text: String,
    /// 子会话发起的模型调用次数。
    pub steps: u32,
    /// 子会话执行的工具调用次数。
    pub tool_calls: u32,
    /// 子会话消耗的 prompt token 数。
    pub input_tokens: u64,
    /// 子会话消耗的 completion token 数。
    pub output_tokens: u64,
}

/// 在同一个 host 上并发运行多个 spec。
///
/// 每个 spec 各起独立会话，结果互不影响；返回向量与 `specs` 顺序一致，
/// 单个 spec 失败不会中断其他 spec。
pub async fn run_all(
    host: &Arc<SubagentHost>,
    parent: &ParentInfo,
    specs: Vec<SubagentSpec>,
) -> Vec<Result<SubagentOutcome>> {
    let tasks = specs.into_iter().map(|spec| {
        let host = Arc::clone(host);
        let parent = parent.clone();
        async move { host.run(&parent, spec).await }
    });
    futures::future::join_all(tasks).await
}

/// 并发运行多个 spec，同时最多 `max_concurrency` 个。
///
/// 返回向量与 `specs` 顺序一致，单个 spec 失败不影响其他 spec；`cancel`
/// 一旦置位，排队中的 spec 直接被拒绝，已在运行的子会话被停止。
pub async fn run_all_with_limit(
    host: &Arc<SubagentHost>,
    parent: &ParentInfo,
    specs: Vec<SubagentSpec>,
    max_concurrency: usize,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<Result<SubagentOutcome>> {
    let semaphore = Arc::new(tokio::sync::Semaphore::new(max_concurrency.max(1)));
    let tasks = specs.into_iter().map(|spec| {
        let host = Arc::clone(host);
        let parent = parent.clone();
        let cancel = cancel.clone();
        let semaphore = Arc::clone(&semaphore);
        async move {
            let _permit = match semaphore.acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => return Err(TeamError::Cancelled),
            };
            if let Some(flag) = &cancel {
                if flag.load(Ordering::SeqCst) {
                    return Err(TeamError::Cancelled);
                }
            }
            host.run_cancellable(&parent, spec, cancel).await
        }
    });
    futures::future::join_all(tasks).await
}
