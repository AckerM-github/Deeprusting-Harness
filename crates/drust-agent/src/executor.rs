//! 执行 seam：一个 step 的工具调用如何变成已完成的结果。
//!
//! 哪些调用允许执行（审批）由循环决定，每个结果也由循环落日志；允许的调用
//! 如何分批、如何并发、turn 取消时如何中途收手，都藏在 `ToolExecutor` 后面，
//! 宿主可以替换这套策略而不碰循环。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use drust_core::CallId;
use drust_llm::ToolCall;
use drust_tools::{Registry, ToolContext, ToolError, ToolOutcome};

use crate::hooks::{notify, NoopHooks, RunHooks};

/// 一次完成的工具执行：返回了什么、为什么失败、花了多久。打成一个结构体，
/// 让一批执行结果更好读。
///
/// 因为 `ToolExecutor::execute` 会返回它，所以必须公开：其他 crate 可以实现
/// 的 trait 不能在签名里暴露 crate 私有类型。
#[derive(Clone, Debug)]
pub struct ToolRun {
    /// 工具产出，内容和模型将读到的完全一致。
    pub outcome: ToolOutcome,
    /// 调用失败时的稳定机器可读错误码。
    pub error_code: Option<String>,
    /// 这次调用的挂钟耗时，不含观察者回调。
    pub duration_ms: u64,
}

/// 执行一个 step 里已经宣告过的调用。
///
/// 调用按模型给出的顺序排列、且已经作为 `tool.call` 落盘；返回的向量长度
/// 与顺序都与输入一致，`None` 槽位表示该调用在开始前就被取消，因此没有结果。
#[async_trait::async_trait]
pub trait ToolExecutor: Send + Sync {
    /// 执行这一批调用，为每个调用返回一个槽位。
    async fn execute(
        &self,
        calls: &[(CallId, ToolCall)],
        ctx: &ToolContext,
        cancel: &Arc<AtomicBool>,
    ) -> Vec<Option<ToolRun>>;
}

/// 默认执行器：基于工具注册表，按「并行是否安全」分批。
///
/// 连续的 parallel-safe 调用会并发重叠；非 parallel-safe 的调用独占一批，
/// 因此绝不会和其他调用同时跑。取消标志只在批次之间检查，绝不在一批中间
/// 检查。
pub struct NativeExecutor {
    tools: Registry,
    hooks: Arc<dyn RunHooks>,
}

impl NativeExecutor {
    /// 基于注册表构建执行器，不挂任何观察者。
    pub fn new(tools: Registry) -> Self {
        Self {
            tools,
            hooks: Arc::new(NoopHooks),
        }
    }

    /// 挂上在每次调用开始/结束时被告知的观察者。
    ///
    /// `AgentLoop` 的默认执行器就是这样拿到循环自己的 hooks 的；独立使用者
    /// 可以保留默认的空实现。
    pub fn with_hooks(mut self, hooks: Arc<dyn RunHooks>) -> Self {
        self.hooks = hooks;
        self
    }
}

#[async_trait::async_trait]
impl ToolExecutor for NativeExecutor {
    async fn execute(
        &self,
        calls: &[(CallId, ToolCall)],
        ctx: &ToolContext,
        cancel: &Arc<AtomicBool>,
    ) -> Vec<Option<ToolRun>> {
        let mut outcomes: Vec<Option<ToolRun>> = calls.iter().map(|_| None).collect();
        let mut index = 0;
        while index < calls.len() {
            // 取消只在批与批之间响应：已经开跑的一批要么跑完，要么按各自的
            // 取消语义收尾，避免留下半批副作用。
            if cancel.load(Ordering::SeqCst) {
                return outcomes;
            }
            let parallel = self.tools.parallel_safe(&calls[index].1.name);
            let mut end = index + 1;
            if parallel {
                // 把往后连续的 parallel-safe 调用并入同一批，最大化重叠。
                while end < calls.len() && self.tools.parallel_safe(&calls[end].1.name) {
                    end += 1;
                }
            }
            let futures: Vec<_> = calls[index..end]
                .iter()
                .map(|(call_id, call)| {
                    // 即使共享 context 由别的调用方构建，每个调用也要看到循环
                    // 的取消标志。
                    let mut call_ctx =
                        ToolContext::with_cancel_flag(ctx.cwd().to_path_buf(), Arc::clone(cancel));
                    if let Some(sandbox) = ctx.sandbox() {
                        call_ctx = call_ctx.with_sandbox(sandbox);
                    }
                    let name = call.name.clone();
                    let arguments = call.arguments.clone();
                    let call_id = call_id.clone();
                    let tools = &self.tools;
                    let hooks = Arc::clone(&self.hooks);
                    async move {
                        notify(|| hooks.tool_call_started(&call_id, &name, &arguments));
                        let started = Instant::now();
                        let (outcome, error_code) =
                            run_tool(tools, &name, &arguments, &call_ctx).await;
                        ToolRun {
                            outcome,
                            error_code,
                            duration_ms: started.elapsed().as_millis() as u64,
                        }
                    }
                })
                .collect();
            let batch = futures::future::join_all(futures).await;
            // 按模型给出的顺序而非完成顺序上报结束，让并行批次对观察者保持
            // 确定性。
            for (offset, run) in batch.into_iter().enumerate() {
                let (call_id, call) = &calls[index + offset];
                notify(|| {
                    self.hooks.tool_call_finished(
                        call_id,
                        &call.name,
                        &call.arguments,
                        &run.outcome,
                        run.duration_ms,
                    )
                });
                outcomes[index + offset] = Some(run);
            }
            index = end;
        }
        outcomes
    }
}

/// 执行一个工具，把各种失败都转成模型可读的结果。
async fn run_tool(
    tools: &Registry,
    name: &str,
    arguments: &str,
    ctx: &ToolContext,
) -> (ToolOutcome, Option<String>) {
    let args: serde_json::Value = match serde_json::from_str(arguments) {
        Ok(args) => args,
        Err(err) => {
            // 参数不是合法 JSON 属于调用方错误：照常返回结果，不 panic。
            return (
                ToolOutcome::error(format!("tool arguments are not valid JSON: {err}")),
                Some("invalid_arguments".to_string()),
            );
        }
    };
    match tools.call(name, args, ctx).await {
        Ok(outcome) => {
            // 工具自己报告的错误也要带上稳定错误码，便于上层区分失败类型。
            let code = outcome.is_error.then(|| "tool_error".to_string());
            (outcome, code)
        }
        Err(err) => (ToolOutcome::error(err.to_string()), Some(error_code(&err))),
    }
}

/// 把工具层错误映射成稳定的机器可读错误码。
fn error_code(err: &ToolError) -> String {
    match err {
        ToolError::InvalidArgs(_) => "invalid_arguments",
        ToolError::Unknown(_) => "unknown_tool",
        ToolError::Duplicate(_) => "duplicate_tool",
        ToolError::NotFound(_) => "not_found",
        ToolError::Io(_) => "io",
        ToolError::Denied(_) => "denied",
        ToolError::Timeout(_) => "timeout",
        ToolError::Cancelled => "cancelled",
    }
    .to_string()
}
