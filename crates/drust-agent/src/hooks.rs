//! 循环的观察者回调。
//!
//! 每个方法都有空默认实现；循环会吞掉回调里的 panic，所以一个坏掉的 sink
//! 拖不垮一次 run。回调只用于流式展示与 trace，不得写会话日志。

use drust_core::{CallId, Message, RunId};
use drust_llm::ModelReply;
use drust_session::RunStatus;
use drust_tools::ToolOutcome;

use crate::approval::ApprovalRequest;
use crate::context::ContextPlan;

/// 流式与生命周期回调。
pub trait RunHooks: Send + Sync {
    /// 一次 run 开始。
    fn run_started(&self, _run: &RunId) {}
    /// 一个 step 开始；`step` 是从 0 开始的序号。
    fn step_started(&self, _step: u32) {}
    /// 收到一段来自 provider 的文本增量。
    fn text_delta(&self, _delta: &str) {}
    /// 收到一段来自 provider 的推理增量。
    fn reasoning_delta(&self, _delta: &str) {}
    /// 某个 step 的 assistant 消息已落盘。
    fn assistant_message(&self, _message: &Message) {}
    /// 一次模型调用返回，带上 provider 计费的用量与耗时。观察者用它写 trace；
    /// 这些内容从不写进会话日志。
    fn model_call_finished(
        &self,
        _step: u32,
        _duration_ms: u64,
        _request: &ContextPlan,
        _reply: &ModelReply,
    ) {
    }
    /// 一次工具调用即将执行，附带原始参数 JSON。
    fn tool_call_started(&self, _call: &CallId, _name: &str, _arguments: &str) {}
    /// 一次工具调用结束，附带挂钟耗时。
    fn tool_call_finished(
        &self,
        _call: &CallId,
        _name: &str,
        _arguments: &str,
        _outcome: &ToolOutcome,
        _duration_ms: u64,
    ) {
    }
    /// 一次工具调用正在等审批决定。
    fn approval_requested(&self, _request: &ApprovalRequest) {}
    /// 一段摘要替换了较旧的一整块消息。
    ///
    /// `id` 是确定性 compaction id，`covered` 是被替换的消息条数，
    /// `summary_tokens` 是顶替它们的摘要的估算大小。
    fn compacted(&self, _id: &str, _covered: usize, _summary_tokens: u64) {}
    /// run 到达终态。
    fn run_finished(&self, _status: RunStatus, _text: &str) {}
}

/// 丢弃所有回调。
pub struct NoopHooks;

impl RunHooks for NoopHooks {}

/// 绝不让观察者弄坏一次 run：回调里的 panic 一律吞掉。
pub(crate) fn notify(action: impl FnOnce()) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(action));
}
