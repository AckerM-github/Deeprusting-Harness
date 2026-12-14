//! agent 循环：一次跑一个 turn，每一步都先提交进会话日志。
//!
//! 本 crate 不持有自己的 I/O 策略：它经 `drust-session` 读会话，向
//! `drust-llm` 的 provider 一次要一步，经 `drust-tools` 执行工具，再把做过
//! 的事全部经 session writer 写回日志；与全仓库共享的词汇（消息、ID、时间）
//! 来自 `drust-core`。
//!
//! 关键不变量：每个决定都基于已落盘事件；日志只有一个写入口，循环不绕过
//! `SessionWriter` 落盘。

mod agent;
mod approval;
mod budget;
mod compact;
mod context;
mod error;
mod events;
mod executor;
mod hooks;
mod idempotency;
mod interceptor;
mod question;
mod runner;
mod title;

/// Agent 抽象、装配声明与可替换实现的工厂。
pub use agent::{Agent, AgentFactory, AgentLoopFactory, AgentSpec};
/// 审批 seam：审批请求、审批策略与内置 approver。
pub use approval::{approval_id_for, AllowAll, ApprovalPolicy, ApprovalRequest, Approver, DenyAll};
/// 预算上限、用量记账与停止原因。
pub use budget::{BudgetLimits, BudgetStop, BudgetUsage};
/// 上下文压缩：范围选择、结果裁剪、摘要生成与确定性 id。
pub use compact::{
    compaction_id, prune_tool_results, select_range, select_range_by_budget, Compaction,
    CompactionPolicy, PrunePolicy, SUMMARY_RESERVE_TOKENS,
};
/// 把折叠后的会话装配成一次模型请求，并提供 token 估算。
pub use context::{estimate_tokens, plan, ContextPlan};
/// 循环的失败类型与结果别名。
pub use error::{AgentError, Result};
/// 工具调用事件总线：同步策略钩子，可以一票否决。
pub use events::{Denial, EventBus, PolicyHook, ToolCallEvent, ToolCallHandler, Verdict};
/// 执行 seam：把一批已宣告的调用变成逐个完成的结果。
pub use executor::{NativeExecutor, ToolExecutor, ToolRun};
/// 循环的观察者回调。
pub use hooks::{NoopHooks, RunHooks};
/// 工具调用的稳定去重键。
pub use idempotency::idempotency_key;
/// 循环内拦截链：固定拦截点、`Decision`、有序链与注册表。
pub use interceptor::{
    AppliedChange, Decision, InterceptOutcome, InterceptPoint, Interceptor, InterceptorChain,
    InterceptorDenial, InterceptorError, InterceptorRegistry, RequestContext, StepContext,
    ToolPostContext, ToolPostValue, ToolPreContext, INTERCEPTOR_DENIED_CODE,
    INTERCEPTOR_ERROR_CODE, INTERCEPTOR_PANIC_CODE,
};
/// 向用户提问的 seam 与问答类型。
pub use question::{NoUser, QuestionAnswer, QuestionAsker, QuestionRequest, SharedQuestionAsker};
/// turn 循环本体与一次 run 的结果。
pub use runner::{AgentLoop, RunResult};
/// 会话自动起标题：清洗规则与策略。
pub use title::{normalize_title, TitlePolicy};
