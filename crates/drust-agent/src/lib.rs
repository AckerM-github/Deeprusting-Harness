//! The agent loop: one turn at a time, every step committed to the log.
//!
//! The loop owns no I/O policy of its own. It reads a session through
//! `drust-session`, asks a `drust-llm` provider for one step at a time, runs
//! tools through `drust-tools`, and writes everything it did back through the
//! session writer. Vocabulary it shares with the rest of the workspace comes
//! from `drust-core`.

mod approval;
mod budget;
mod compact;
mod context;
mod error;
mod events;
mod executor;
mod hooks;
mod idempotency;
mod question;
mod runner;
mod title;

pub use approval::{approval_id_for, AllowAll, ApprovalPolicy, ApprovalRequest, Approver, DenyAll};
pub use budget::{BudgetLimits, BudgetStop, BudgetUsage};
pub use compact::{
    compaction_id, prune_tool_results, select_range, select_range_by_budget, Compaction,
    CompactionPolicy, PrunePolicy, SUMMARY_RESERVE_TOKENS,
};
pub use context::{estimate_tokens, plan, ContextPlan};
pub use error::{AgentError, Result};
pub use events::{Denial, EventBus, ToolCallEvent, ToolCallHandler, Verdict};
pub use executor::{NativeExecutor, ToolExecutor, ToolRun};
pub use hooks::{NoopHooks, RunHooks};
pub use idempotency::idempotency_key;
pub use question::{NoUser, QuestionAnswer, QuestionAsker, QuestionRequest, SharedQuestionAsker};
pub use runner::{AgentLoop, RunResult};
pub use title::{normalize_title, TitlePolicy};
