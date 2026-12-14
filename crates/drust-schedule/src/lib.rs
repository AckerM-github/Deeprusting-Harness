//! 调度能力：计划任务的规则、持久化、到期触发编排与触发审计。
//!
//! 任务表（`schedules.json`）、触发审计（`schedule-fires.jsonl`）、在跑登记与重叠防护
//! 都在这里；`runtime-schedule` 行把 [`ScheduleService`] 装进 kernel 服务表，宿主实现
//! [`ScheduleDriver`] 来跑一轮并通知窗口，ticker 与回合执行归宿主（B15）。
//! 不变量：先落盘再触发；错过多次只补一次；上一轮没跑完不重叠启动；`running` 不进磁盘。

mod fire;
mod host;
mod service;
mod store;

pub use fire::{
    append_fire, fires_path, FireOutcome, FireRecord, APPROVAL_ALLOW, FIRES_MAX_BYTES,
    SOURCE_SCHEDULE,
};
pub use host::{CancelAction, CancelSlot, ScheduleDriver, SchedulesChanged};
pub use service::{FireTask, ScheduleService};
pub use store::{now_secs, schedules_path, Clock, DueFire, Schedule, ScheduleStore};
