//! 调度服务与宿主之间的契约：状态变化通知、一次触发的执行结果与取消槽。
//!
//! 宿主（桌面窗口、测试记录器）实现 [`ScheduleDriver`]：真正跑一轮、把状态变化
//! 通知出去。调度服务只认这个契约，不认识 tauri、headless 或任何窗口类型；这样
//! 规则与触发编排可以脱离窗口测试，宿主各自决定怎么执行与展示。

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::Serialize;

use crate::fire::{FireOutcome, FireRecord, SOURCE_SCHEDULE};
use crate::store::DueFire;

/// 宿主挂到取消槽上的动作：请求停掉当前 turn，返回请求是否交给了运行中的 turn。
pub type CancelAction = Arc<dyn Fn() -> bool + Send + Sync>;

/// 任务表或在跑状态的变化，宿主据此通知 UI（桌面事件 `schedules-changed`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedulesChanged {
    /// `started`（后台轮刚刚开始）或 `finished`（已收尾并写好触发日志）。
    pub phase: &'static str,
    /// 任务 id。
    pub schedule: String,
    /// 本轮新建的会话 id；出错或还没建会话时缺省。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// 这一轮的错误信息；成功时缺省。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 触发来源；后台定时轮固定 `schedule`，UI 据此与交互轮区分。
    pub source: &'static str,
}

impl SchedulesChanged {
    // 在跑标记刚登记、宿主还没 spawn 这一轮时发。
    pub(crate) fn started(schedule: &str) -> Self {
        Self {
            phase: "started",
            schedule: schedule.to_string(),
            session: None,
            error: None,
            source: SOURCE_SCHEDULE,
        }
    }

    // 收尾并写完触发审计之后发；出错的一轮没有会话，UI 不刷新侧栏。
    pub(crate) fn finished(record: &FireRecord) -> Self {
        let session = record.session();
        Self {
            phase: "finished",
            schedule: record.schedule_id().to_string(),
            session: (!session.is_empty()).then(|| session.to_string()),
            error: record.error().map(str::to_string),
            source: SOURCE_SCHEDULE,
        }
    }
}

/// 一次触发的取消槽：调度服务保存它，宿主在启动 turn 前把真正的取消动作挂上来。
///
/// `cancel(id)` 只调用挂上的动作；还没挂上时返回 `false`（与 headless 的
/// `CancelToken` 在绑定 loop 取消标志前不可取消的语义一致）。
#[derive(Clone, Default)]
pub struct CancelSlot {
    action: Arc<Mutex<Option<CancelAction>>>,
}

impl CancelSlot {
    /// 尚未挂上取消动作。
    pub fn new() -> Self {
        Self::default()
    }

    /// 挂上真正的取消动作；重复挂载以最后一次为准。
    pub fn attach(&self, action: CancelAction) {
        if let Ok(mut slot) = self.action.lock() {
            *slot = Some(action);
        }
    }

    /// 请求停掉正在跑的那一轮；没有挂上动作或动作报告未绑定 turn 时返回 `false`。
    pub fn cancel(&self) -> bool {
        self.action
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
            .is_some_and(|action| action())
    }
}

/// 宿主必须提供的两件事：执行一轮到期触发，以及把状态变化通知出去。
///
/// 触发编排（占位、重叠防护、触发审计、收尾通知）由 [`crate::ScheduleService`]
/// 负责；这里只放宿主自己的东西（窗口会话槽、配置、事件发送、headless 调用）。
#[async_trait]
pub trait ScheduleDriver: Send + Sync + 'static {
    /// 执行一轮到期触发，返回真实会话与结果。
    ///
    /// `cancel` 是调度服务保存的取消槽：宿主在启动这一轮时把取消动作挂上来，
    /// 用户随后取消任务时调度服务才能请求停掉它。实现可以提前返回失败
    /// （例如没配置或并发上限），结果会原样进触发审计。
    async fn run_fire(&self, fire: &DueFire, cancel: &CancelSlot) -> FireOutcome;

    /// 任务表或某个任务的在跑状态变了。
    fn schedules_changed(&self, change: &SchedulesChanged);

    /// 后台轮新建或改动了会话，侧栏需要刷新。
    fn sessions_changed(&self);
}
