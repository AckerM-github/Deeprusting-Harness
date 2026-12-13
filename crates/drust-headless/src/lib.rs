//! Headless DeepRusting: the same loop the desktop will drive, with terminal
//! output and no UI.
//!
//! The crate owns three things the loop deliberately does not: where data
//! lives, which provider settings come from the environment, and how progress
//! is printed while a turn is still running.

mod config;
mod error;
mod paths;
mod run;
mod search;
mod session_store;
mod stream;
mod view;

pub use config::{ApprovalMode, HeadlessConfig};
pub use drust_agent::{CompactionPolicy, RunResult};
// 能力类型统一由 runtime 转出：headless 不再直接依赖这些 crate。
pub use drust_runtime::drust_sandbox::SandboxMode;
pub use drust_runtime::drust_session::{RunStatus, TurnReason};
pub use drust_runtime::{FanoutHooks, OutputHooks, OutputMode, TelemetryHooks};
pub use error::{HeadlessError, Result};
pub use paths::{data_dir, ensure_sessions_dir, sessions_dir};
pub use run::{
    resume_turn, resume_turn_with, run_scheduled_turn, run_turn, run_turn_streaming, run_turn_with,
    CancelToken, TurnOutcome,
};
pub use search::{search_session, search_sessions, SearchHit, SearchResults};
pub use session_store::{fork_session, list_sessions, session_path, SessionSummary};
pub use stream::{now_millis, StreamHooks, TurnEvent, UiMessage, UiToolCall, UiTurnReason};
pub use view::{list_rows, load_view, SessionRow, SessionViewDto};
