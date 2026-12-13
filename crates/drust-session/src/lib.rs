//! Append-only session log for DeepRusting.
//!
//! One session is one file: a header line, then events. The log is the only
//! source of truth; everything a model sees or a UI renders is a pure function
//! of it (`fold`). This crate owns the bytes and knows nothing about providers,
//! tools, or async runtimes.

pub mod envelope;
pub mod error;
pub mod event;
pub mod fold;
pub mod fork;
pub mod header;
pub mod paths;
pub mod reader;
pub mod writer;

pub use envelope::{Event, EventIds};
pub use error::{Result, SessionError};
pub use event::{
    is_question_id, new_question_id, question_id_for, AbortBy, ApprovalDecidedData,
    ApprovalOutcome, ApprovalRecord, ApprovalRequestedData, AssistantMessageData, Budgets,
    Correlation, CwdChangedData, Empty, EventKind, FinishReason, HookDeniedData, McpServerData,
    MessageData, ModelSelectedData, QuestionAnsweredBy, QuestionAnsweredData,
    QuestionRequestedData, RunCheckpointData, RunFinishedData, RunStartedData, RunStatus,
    ScheduleFiredData, SessionForkedData, TodoData, TodoWrittenData, ToolCallData, ToolCallRecord,
    ToolCallStatus, ToolResultData, TurnEndedData, TurnReason, WorkspaceChangedData,
    WorkspaceFileData,
};
pub use fold::{fold, GoalState, SessionView, WorkspaceDiff, WorkspaceFile};
pub use fork::{fork, ForkError};
pub use header::{Origin, SessionHeader, SCHEMA};
pub use reader::{read_session, LoadedSession};
pub use writer::SessionWriter;
