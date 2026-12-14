//! `ScheduleService`：计划任务的总入口。
//!
//! 把任务表、注入时钟、在跑登记与触发审计放在一起：增删改查与到期判定直接走任务表，
//! `begin_dispatch` 负责占位（重叠防护）与开始通知，[`FireTask::run`] 负责执行一轮、
//! 记审计、收尾通知。宿主只实现 [`ScheduleDriver`]；ticker 与真正的 turn 执行仍归宿主
//! （B15：桌面宿主决定调度，headless/CLI 不假装有守护进程）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::fire::append_fire;
use crate::host::{CancelSlot, ScheduleDriver, SchedulesChanged};
use crate::store::{now_secs, Clock, DueFire, Schedule, ScheduleStore};

/// 调度服务：规则、持久化、到期触发编排与触发审计的统一入口。
///
/// 克隆只是共享同一个引擎（`Arc`）；进程内可以有多个实例指向同一份数据目录，
/// 但持久化与在跑登记归各自实例，宿主应只用一个长生命周期实例做 ticker。
#[derive(Clone)]
pub struct ScheduleService {
    core: Arc<Core>,
}

/// 服务内部共享状态；要在 `FireTask` 里继续持有，所以单独用 `Arc`。
struct Core {
    store: Mutex<ScheduleStore>,
    clock: Clock,
    /// 正在跑的任务：id → 这一轮的取消槽。既是「在跑」标记，也是取消入口。
    running: Mutex<HashMap<String, CancelSlot>>,
    /// 任务表与触发审计所在的数据目录。
    data_dir: PathBuf,
}

impl ScheduleService {
    /// 以真实系统时钟载入 `data_dir` 的任务表并先让 ticker 保持停止。
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self::with_clock(data_dir, Arc::new(now_secs))
    }

    /// 与 [`ScheduleService::new`] 相同，但用注入的时钟取「现在」；测试借此推进到点，
    /// 不必改系统时间，也不必真的等上几十秒。
    pub fn with_clock(data_dir: impl Into<PathBuf>, clock: Clock) -> Self {
        let data_dir = data_dir.into();
        let now = clock();
        Self {
            core: Arc::new(Core {
                store: Mutex::new(ScheduleStore::load_at(&data_dir, now)),
                clock,
                running: Mutex::new(HashMap::new()),
                data_dir,
            }),
        }
    }

    /// 任务表与触发审计所在的数据目录。
    pub fn data_dir(&self) -> &Path {
        &self.core.data_dir
    }

    /// 按插入顺序返回全部任务，`running` 按当前在跑的任务装饰。
    pub fn list(&self) -> Vec<Schedule> {
        let running = self.running_ids();
        match self.lock() {
            Ok(store) => store
                .schedules()
                .iter()
                .map(|schedule| Schedule {
                    running: running.contains(&schedule.id),
                    ..schedule.clone()
                })
                .collect(),
            Err(()) => Vec::new(),
        }
    }

    /// 当前正在跑的任务 id。
    pub fn running_ids(&self) -> Vec<String> {
        self.core
            .running
            .lock()
            .map(|running| running.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// 某个任务是否正在跑。
    pub fn is_running(&self, id: &str) -> bool {
        self.core
            .running
            .lock()
            .is_ok_and(|running| running.contains_key(id))
    }

    /// 新增一条任务；见 [`ScheduleStore::create`]。
    pub fn create(
        &self,
        prompt: &str,
        every_secs: Option<u64>,
        at: Option<String>,
        utc_offset_secs: Option<i32>,
    ) -> Result<Schedule, String> {
        let now = (self.core.clock)();
        let mut store = self
            .lock()
            .map_err(|()| "the schedule table is unavailable".to_string())?;
        store.create(prompt, every_secs, at, utc_offset_secs, now)
    }

    /// 修改一条任务的提示词与节奏；在跑的轮不受影响，下一轮起用新内容。
    pub fn update(
        &self,
        id: &str,
        prompt: &str,
        every_secs: Option<u64>,
        at: Option<String>,
        utc_offset_secs: Option<i32>,
    ) -> Result<Schedule, String> {
        let now = (self.core.clock)();
        let running = self.is_running(id);
        let mut store = self
            .lock()
            .map_err(|()| "the schedule table is unavailable".to_string())?;
        let mut schedule = store.update(id, prompt, every_secs, at, utc_offset_secs, now)?;
        schedule.running = running;
        Ok(schedule)
    }

    /// 暂停或恢复一条任务；`None` 翻转当前状态。
    pub fn toggle(&self, id: &str, paused: Option<bool>) -> Result<Schedule, String> {
        let now = (self.core.clock)();
        let running = self.is_running(id);
        let mut store = self
            .lock()
            .map_err(|()| "the schedule table is unavailable".to_string())?;
        let mut schedule = store.toggle(id, paused, now)?;
        schedule.running = running;
        Ok(schedule)
    }

    /// 删除一条任务，返回 id 是否存在；还在跑的这一轮会一并请求停掉。
    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let removed = {
            let mut store = self
                .lock()
                .map_err(|()| "the schedule table is unavailable".to_string())?;
            store.delete(id)?
        };
        if removed {
            self.cancel(id);
        }
        Ok(removed)
    }

    /// 请求停掉某个任务正在跑的后台轮；返回是否真的把请求交给了运行中的 turn。
    ///
    /// `false` 表示没有在跑的轮（或取消动作还没挂到 loop 上），不是错误。
    pub fn cancel(&self, id: &str) -> bool {
        let slot = self
            .core
            .running
            .lock()
            .ok()
            .and_then(|running| running.get(id).cloned());
        slot.is_some_and(|slot| slot.cancel())
    }

    /// 把所有到期任务标记为已触发并返回（先持久化再返回，见 [`ScheduleStore::take_due`]）。
    pub fn tick(&self, now: i64) -> Vec<DueFire> {
        self.core
            .store
            .lock()
            .map(|mut store| store.take_due(now))
            .unwrap_or_default()
    }

    /// 用注入时钟取「现在」，再把到期任务标记为已触发并返回；ticker 每次扫描调用它。
    pub fn tick_now(&self) -> Vec<DueFire> {
        self.tick((self.core.clock)())
    }

    /// 为一条到期任务占位并通知开始；返回需要宿主交给自己的异步运行时执行的 [`FireTask`]。
    ///
    /// 同一任务上一轮没跑完时直接返回 `None`，不会叠出第二个 turn。返回 `Some` 后
    /// 调用方必须 spawn/await 这个任务，否则在跑登记不会解除。
    pub fn begin_dispatch(
        &self,
        driver: Arc<dyn ScheduleDriver>,
        fire: DueFire,
    ) -> Option<FireTask> {
        let cancel = CancelSlot::new();
        {
            let Ok(mut running) = self.core.running.lock() else {
                eprintln!("[drust-schedule] the running table is unavailable");
                return None;
            };
            if running.contains_key(&fire.schedule.id) {
                eprintln!(
                    "[drust-schedule] schedule {} is still running; skipping this slot",
                    fire.schedule.id
                );
                return None;
            }
            running.insert(fire.schedule.id.clone(), cancel.clone());
        }
        driver.schedules_changed(&SchedulesChanged::started(&fire.schedule.id));
        Some(FireTask {
            service: self.clone(),
            driver,
            fire,
            cancel,
        })
    }

    // 收尾时把在跑登记移除；审计写失败也不影响解除登记。
    fn finish_run(&self, id: &str) {
        if let Ok(mut running) = self.core.running.lock() {
            running.remove(id);
        }
    }
}

impl ScheduleService {
    // 锁中毒统一映射为空错误，由调用方转成「任务表不可用」，不把 PoisonError 漏给 IPC。
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, ScheduleStore>, ()> {
        self.core.store.lock().map_err(|_| ())
    }
}

/// 一次已经占位、等待宿主异步运行时执行的到期触发。
pub struct FireTask {
    service: ScheduleService,
    driver: Arc<dyn ScheduleDriver>,
    fire: DueFire,
    cancel: CancelSlot,
}

impl FireTask {
    /// 跑这一轮并完成触发审计与收尾通知；调用方负责把它交给自己的异步运行时。
    ///
    /// 顺序与 B15 一致：宿主执行器先跑完一轮，再追加 `schedule-fires.jsonl`、
    /// 解除在跑登记、发 `finished` 通知，最后在有新会话时刷新会话列表。
    pub async fn run(self) {
        let outcome = self.driver.run_fire(&self.fire, &self.cancel).await;
        let record = outcome.into_record(&self.fire.schedule, &self.fire);
        append_fire(&self.service.core.data_dir, &record);
        self.service.finish_run(&self.fire.schedule.id);
        self.driver
            .schedules_changed(&SchedulesChanged::finished(&record));
        // 只有真的建了会话才需要刷新侧栏；出错的那一轮没有新会话。
        if !record.session().is_empty() {
            self.driver.sessions_changed();
        }
    }

    /// 这一轮的取消槽；宿主/测试可在 run 之外查看或挂取消动作。
    pub fn cancel_slot(&self) -> &CancelSlot {
        &self.cancel
    }

    /// 这一轮的到期快照（任务、槽位时间与跳过次数）。
    pub fn fire(&self) -> &DueFire {
        &self.fire
    }
}
