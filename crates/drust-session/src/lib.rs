//! DeepRusting 的追加式会话日志。
//!
//! 一个会话就是一个文件：一行 header，然后是若干事件。日志是唯一事实来源，
//! 模型看到的、UI 渲染的一切都是它的纯函数（`fold`）。
//!
//! 本 crate 只负责字节与结构，不知道 provider、工具或 async runtime；日志只追加、
//! 不原地修改，seq 连续且 ts 不倒退是全局不变量。

pub mod envelope;
pub mod error;
pub mod event;
pub mod fold;
pub mod fork;
pub mod header;
pub mod paths;
pub mod reader;
pub mod writer;

/// 事件信封与关联 ID。
pub use envelope::{Event, EventIds};
/// 会话日志的错误类型与结果别名。
pub use error::{Result, SessionError};
/// 全部事件类型、载荷与关联规则。
pub use event::{
    is_question_id, new_question_id, question_id_for, AbortBy, ApprovalDecidedData,
    ApprovalOutcome, ApprovalRecord, ApprovalRequestedData, AssistantMessageData, Budgets,
    Correlation, CwdChangedData, Empty, EventKind, FinishReason, HookDeniedData,
    InterceptorAppliedData, InterceptorDeniedData, McpServerData, MessageData, ModelSelectedData,
    QuestionAnsweredBy, QuestionAnsweredData, QuestionRequestedData, RunCheckpointData,
    RunFinishedData, RunStartedData, RunStatus, ScheduleFiredData, SessionForkedData, TodoData,
    TodoWrittenData, ToolCallData, ToolCallRecord, ToolCallStatus, ToolResultData, TurnEndedData,
    TurnReason, WorkspaceChangedData, WorkspaceFileData,
};
/// 纯函数式折叠：事件流 → 视图。
pub use fold::{fold, GoalState, SessionView, WorkspaceDiff, WorkspaceFile};
/// 从已有会话切出子会话。
pub use fork::{fork, ForkError};
/// 会话 header 与 schema 版本。
pub use header::{Origin, SessionHeader, SCHEMA};
/// 读取并校验整份日志：文件与进程内字节两种来源。
pub use reader::{read_memory, read_session, LoadedSession, SkippedEvent};
/// 单写者日志写入器，含内存后端的构造入口。
pub use writer::{create_in_memory, open_in_memory, SessionWriter};
