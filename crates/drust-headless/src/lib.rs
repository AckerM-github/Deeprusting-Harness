//! headless 版 DeepRusting：与桌面端共用同一个 agent loop，但只输出到终端、没有 UI。
//!
//! 本 crate 负责 loop 刻意不管的三件事：数据放在哪、环境中能读到哪些 provider
//! 配置、turn 运行期间如何打印进度；模型调用、工具执行、事件格式都不在这里实现。
//!
//! 关键不变量：同一份配置与提示词下，headless 与桌面端走同一条 runtime 装配路径、
//! 写出同样的事件日志；任何 UI 专属状态都不进会话日志。

mod config;
mod error;
mod manage;
mod paths;
mod run;
mod search;
mod session_store;
mod stream;
mod view;

/// 单次运行的配置与需要确认的工具如何处理。
pub use config::{ApprovalMode, HeadlessConfig};
/// agent loop 的压缩策略与运行结果类型，headless 直接转出。
pub use drust_agent::{CompactionPolicy, RunResult};
// 能力类型统一由 runtime 转出：headless 不再直接依赖这些 crate。
/// 沙箱模式；由 runtime 转出，headless 不直接依赖 drust-sandbox。
pub use drust_runtime::drust_sandbox::SandboxMode;
/// 调度能力类型（`Schedule` / `ScheduleService` / `DueFire` 等）；由 runtime 的
/// `drust-schedule` 能力 crate 转出，桌面宿主经它实现任务表与窗口 ticker 的衔接。
pub use drust_runtime::drust_schedule;
/// run 的终止状态与停止原因。
pub use drust_runtime::drust_session::{RunStatus, TurnReason};
/// 输出模式、输出观察者与遥测挂载点，装配时由 runtime 提供。
pub use drust_runtime::{FanoutHooks, OutputHooks, OutputMode, TelemetryHooks};
/// headless 的错误类型与结果别名。
pub use error::{HeadlessError, Result};
/// 会话的删除与重命名。
pub use manage::{delete_session, rename_session};
/// 数据目录 / 会话目录的解析与创建。
pub use paths::{data_dir, ensure_sessions_dir, sessions_dir};
/// 跑一轮、流式跑一轮、跑定时任务、续跑，以及取消句柄与产出结构。
pub use run::{
    resume_turn, resume_turn_with, run_scheduled_turn, run_scheduled_turn_with_cancel, run_turn,
    run_turn_streaming, run_turn_with, CancelToken, SessionHost, TurnOutcome,
};
/// 会话搜索入口与结果结构。
pub use search::{search_session, search_sessions, SearchHit, SearchResults};
/// 会话列表、fork 与日志定位。
pub use session_store::{fork_session, list_sessions, session_path, SessionSummary};
/// 事件流：hooks、事件枚举与消息投影。
pub use stream::{now_millis, StreamHooks, TurnEvent, UiMessage, UiToolCall, UiTurnReason};
/// 面向 UI 的会话列表与视图。
pub use view::{list_rows, load_view, SessionRow, SessionViewDto};
