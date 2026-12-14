//! 桌面端的调度宿主适配：30s ticker、窗口会话槽与事件通知，接上 `ScheduleService`。
//!
//! 调度规则、任务表持久化、到期判定、在跑登记与触发审计都在 `drust-schedule` 的
//! `ScheduleService` 里；这里只保留宿主必须提供的东西：30 s ticker（[`ScheduleHost::start`]）、
//! Tauri 窗口/会话槽/事件（[`TauriRuntime`]），以及真正跑一轮时对 headless 的调用
//! （[`fire_turn`] → `run_scheduled_turn_with_cancel`）。
//!
//! 时间戳与前缀一律由调度能力定义；这些类型通过 `drust_headless::drust_schedule`
//! 转出，桌面仍只依赖 headless 这个引擎入口。为了让「到点 → 新会话 → 落盘 → 通知 UI」
//! 整条链路可测，ticker 间隔与宿主能力（[`ScheduleRuntime`]）可注入：测试里用记录器
//! 就能跑真实 ticker 而不必开窗口。

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use drust_headless::drust_schedule::{
    now_secs, CancelSlot, Clock, DueFire, FireOutcome, ScheduleDriver, ScheduleService,
    SchedulesChanged,
};
use drust_headless::{ApprovalMode, CancelToken, HeadlessConfig, RunStatus};
use tauri::{AppHandle, Emitter, Manager};

use crate::slots::{now_millis, SessionSlot, SlotKind};
use crate::state::AppState;

pub use drust_headless::drust_schedule::Schedule;

/// 任务表或任务「在跑」状态变化时发给 UI 的事件名。
pub const SCHEDULES_CHANGED_EVENT: &str = "schedules-changed";
/// 后台轮新建或改动了会话后发给 UI 的事件名，侧栏据此刷新会话列表。
pub const SESSIONS_CHANGED_EVENT: &str = "sessions-changed";

/// 定时器扫描到期条目的间隔。
const TICK: Duration = Duration::from_secs(30);

/// 后台轮需要的宿主能力：取配置、占会话槽、把变化通知 UI。
///
/// 生产实现由 Tauri 的 [`AppHandle`] 提供（[`TauriRuntime`]）；测试里换成记录器，就能在
/// 不开窗口的情况下用真实 ticker 跑完整链路（到点 → 新会话 → 触发日志 → 事件）。
pub trait ScheduleRuntime: Send + Sync + 'static {
    /// 这一轮要用的配置；`None` 表示当前没有可用配置，这一轮以错误收尾。
    fn config(&self) -> Option<HeadlessConfig>;
    /// 任务表或某个任务的在跑状态变了。
    fn schedules_changed(&self, change: &SchedulesChanged);
    /// 后台轮新建了会话，侧栏需要刷新。
    fn sessions_changed(&self);

    /// 在会话槽登记表里为这一轮占一个槽。
    ///
    /// 返回 `Err` 表示没有位置（并发上限），这一轮记成失败并留痕；返回 `Ok(None)`
    /// 表示宿主不参与登记（测试里的记录器就是这样）。
    fn begin_background(&self, _schedule: &str) -> Result<Option<Arc<SessionSlot>>, String> {
        Ok(None)
    }

    /// 收尾时释放槽；成功跑完时把草稿键迁到真实会话 id。
    fn end_background(&self, _slot: &Option<Arc<SessionSlot>>, _session: Option<&str>) {}
}

/// 生产端的后台轮宿主：从 [`AppState`] 取配置，向窗口发事件。
struct TauriRuntime {
    app: AppHandle,
}

impl ScheduleRuntime for TauriRuntime {
    fn config(&self) -> Option<HeadlessConfig> {
        self.app.state::<AppState>().config()
    }

    fn schedules_changed(&self, change: &SchedulesChanged) {
        let _ = self.app.emit(SCHEDULES_CHANGED_EVENT, change.clone());
    }

    fn sessions_changed(&self) {
        let _ = self.app.emit(SESSIONS_CHANGED_EVENT, ());
    }

    fn begin_background(&self, schedule: &str) -> Result<Option<Arc<SessionSlot>>, String> {
        let state = self.app.state::<AppState>();
        let key = format!("draft:schedule:{schedule}:{}", now_millis());
        let title = format!("schedule: {schedule}");
        let config = background_config(state.turn_config(&key, Some(&title))?);
        let slot = state.sessions().slot_for(&key, config, Some(title));
        state
            .sessions()
            .begin(
                &slot,
                SlotKind::Schedule {
                    schedule: schedule.to_string(),
                },
                now_millis(),
            )
            .map_err(|err| err.to_string())?;
        Ok(Some(slot))
    }

    fn end_background(&self, slot: &Option<Arc<SessionSlot>>, session: Option<&str>) {
        let Some(slot) = slot else { return };
        let key = slot.session_id();
        self.app.state::<AppState>().sessions().end(slot);
        if let Some(session) = session {
            self.app.state::<AppState>().sessions().rekey(&key, session);
        }
    }
}

/// 后台轮用的配置：定时任务无人值守，强制 `Allow` 并且不挂交互审批者。
///
/// 否则 Ask 模式会弹一个没人看的审批框，把这一轮挂到 5 分钟超时；触发日志与
/// `schedules-changed` 事件里的 `source`/`approval` 字段把这一点记下来便于对账。
fn background_config(mut config: HeadlessConfig) -> HeadlessConfig {
    config.approval = ApprovalMode::Allow;
    config.approver = None;
    config
}

/// 把桌面宿主适配成调度服务需要的驱动：真正跑一轮 + 通知窗口。
struct RuntimeDriver(Arc<dyn ScheduleRuntime>);

#[async_trait]
impl ScheduleDriver for RuntimeDriver {
    async fn run_fire(&self, fire: &DueFire, cancel: &CancelSlot) -> FireOutcome {
        fire_turn(self.0.as_ref(), fire, cancel).await
    }

    fn schedules_changed(&self, change: &SchedulesChanged) {
        self.0.schedules_changed(change);
    }

    fn sessions_changed(&self) {
        self.0.sessions_changed();
    }
}

/// 跑一次计划好的对话轮次；ticker 不会等待模型调用，因此不会被卡住。
async fn fire_turn(
    runtime: &dyn ScheduleRuntime,
    fire: &DueFire,
    cancel: &CancelSlot,
) -> FireOutcome {
    let schedule = &fire.schedule;
    // 先占会话槽：到并发上限时不排队，直接记失败留痕（触发记录里能看到原因）。
    let slot = match runtime.begin_background(&schedule.id) {
        Ok(slot) => slot,
        Err(err) => {
            eprintln!("[drust-desktop] schedule {} skipped: {err}", schedule.id);
            return FireOutcome::failed(err);
        }
    };
    // 槽里存的是提交时冻结的配置；没有槽（测试宿主）才回退到宿主配置。
    let config = slot
        .as_ref()
        .and_then(|slot| slot.config())
        .or_else(|| runtime.config());
    let Some(config) = config else {
        eprintln!(
            "[drust-desktop] schedule {} fired without a configuration",
            schedule.id
        );
        runtime.end_background(&slot, None);
        return FireOutcome::failed("no configuration");
    };
    let config = background_config(config);
    // 取消入口：调度服务持有取消槽，真正在跑的 turn 由 headless 的 CancelToken 取消；
    // 把 token 的取消动作挂到槽上，`schedule_cancel` 才能停掉这一轮。
    let token = CancelToken::new();
    let token_for_cancel = token.clone();
    cancel.attach(Arc::new(move || token_for_cancel.cancel()));
    let result = drust_headless::run_scheduled_turn_with_cancel(&config, fire, token).await;
    let outcome = match result {
        Ok(outcome) => FireOutcome::finished(
            outcome.session_id.clone(),
            outcome.status == RunStatus::Cancelled,
        ),
        Err(err) => FireOutcome::failed(err.to_string()),
    };
    // 成功才有真实会话 id：把草稿键迁过去，否则按原键释放。
    let session = if outcome.session.is_empty() {
        None
    } else {
        Some(outcome.session.as_str())
    };
    runtime.end_background(&slot, session);
    outcome
}

/// 进程内唯一的调度引擎（`ScheduleService`）与绑定到窗口的 ticker 生命周期。
///
/// 任务表与触发审计归服务；`shutdown` 只控制这台桌面的 ticker 在窗口退出时停下
/// （B15：不做后台守护进程）。
pub struct ScheduleHost {
    service: ScheduleService,
    shutdown: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
}

impl ScheduleHost {
    /// 载入任务表，并先让定时器保持停止。
    pub fn new(data_dir: &Path) -> Self {
        let clock: Clock = Arc::new(now_secs);
        Self::with_clock(data_dir, clock)
    }

    /// 与 [`ScheduleHost::new`] 相同，但用注入的时钟取「现在」；测试借此推进到点，
    /// 不必改系统时间，也不必真的等上几十秒。
    pub fn with_clock(data_dir: &Path, clock: Clock) -> Self {
        Self {
            service: ScheduleService::with_clock(data_dir.to_path_buf(), clock),
            shutdown: Mutex::new(None),
        }
    }

    /// 按插入顺序返回全部任务，`running` 按当前在跑的任务装饰。
    pub fn list(&self) -> Vec<Schedule> {
        self.service.list()
    }

    /// 当前正在跑的任务 id。
    #[cfg(test)]
    pub fn running_ids(&self) -> Vec<String> {
        self.service.running_ids()
    }

    /// 某个任务是否正在跑。
    #[cfg(test)]
    pub fn is_running(&self, id: &str) -> bool {
        self.service.is_running(id)
    }

    /// 新增一条任务；见 `ScheduleService::create`。
    pub fn create(
        &self,
        prompt: &str,
        every_secs: Option<u64>,
        at: Option<String>,
        utc_offset_secs: Option<i32>,
    ) -> Result<Schedule, String> {
        self.service.create(prompt, every_secs, at, utc_offset_secs)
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
        self.service
            .update(id, prompt, every_secs, at, utc_offset_secs)
    }

    /// 暂停或恢复一条任务；`None` 翻转当前状态。
    pub fn toggle(&self, id: &str, paused: Option<bool>) -> Result<Schedule, String> {
        self.service.toggle(id, paused)
    }

    /// 删除一条任务，返回 id 是否存在；还在跑的这一轮会一并请求停掉。
    pub fn delete(&self, id: &str) -> Result<bool, String> {
        self.service.delete(id)
    }

    /// 请求停掉某个任务正在跑的后台轮；返回是否真的把请求交给了运行中的 turn。
    ///
    /// `false` 表示没有在跑的轮（或句柄还没绑定到 loop），不是错误。
    pub fn cancel(&self, id: &str) -> bool {
        self.service.cancel(id)
    }

    /// 把所有到期任务标记为已触发并返回；只测试使用。
    #[cfg(test)]
    pub fn tick(&self, now: i64) -> Vec<DueFire> {
        self.service.tick(now)
    }

    /// 启动一条到期任务的后台轮；只测试使用（生产 ticker 走 `start_with`）。
    #[cfg(test)]
    pub fn dispatch(&self, runtime: Arc<dyn ScheduleRuntime>, fire: DueFire) -> bool {
        let driver: Arc<dyn ScheduleDriver> = Arc::new(RuntimeDriver(runtime));
        let Some(task) = self.service.begin_dispatch(driver, fire) else {
            return false;
        };
        tauri::async_runtime::spawn(task.run());
        true
    }

    /// 启动 30s 定时器；已有定时器会先停掉。
    pub fn start(&self, app: AppHandle) {
        self.start_with(TICK, Arc::new(TauriRuntime { app }));
    }

    /// 启动定时循环：每 `interval` 用注入时钟取一次时间，把到期任务交给 `runtime`。
    ///
    /// 生产端用 [`ScheduleHost::start`]；测试传更短的 interval 与记录器 runtime，
    /// 就能覆盖「tick → 建会话 → 落盘 → 发事件」整条链路。
    pub fn start_with(&self, interval: Duration, runtime: Arc<dyn ScheduleRuntime>) {
        self.stop();
        let (tx, mut rx) = tokio::sync::watch::channel(false);
        if let Ok(mut slot) = self.shutdown.lock() {
            *slot = Some(tx);
        }
        let service = self.service.clone();
        let driver: Arc<dyn ScheduleDriver> = Arc::new(RuntimeDriver(runtime));
        tauri::async_runtime::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() || *rx.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        for fire in service.tick_now() {
                            eprintln!(
                                "[drust-desktop] schedule {} is due (missed {})",
                                fire.schedule.id, fire.missed
                            );
                            if let Some(task) = service.begin_dispatch(Arc::clone(&driver), fire) {
                                tauri::async_runtime::spawn(task.run());
                            }
                        }
                    }
                }
            }
        });
    }

    /// 请求定时器停止；从未启动时调用也安全。
    pub fn stop(&self) {
        if let Ok(mut slot) = self.shutdown.lock() {
            if let Some(tx) = slot.take() {
                let _ = tx.send(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! 桌面调度宿主适配的测试：在跑标记与重叠防护、取消入口、列表装饰不落盘，以及用
    //! 注入时钟 + 真实 ticker + 本地假 server 跑通「到点 → 新会话 → 落盘 → 事件」整条链路。
    //!
    //! 不变量：不访问外网（假 server 监听 127.0.0.1）、每个用例独立临时目录、不依赖
    //! 系统时钟与世界时区设置。纯调度规则/持久化测试在 `drust-schedule` 里。
    use std::fs;
    use std::io::{Read, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
    use std::sync::Condvar;

    use async_trait::async_trait;
    use drust_agent::BudgetLimits;
    use drust_headless::drust_schedule::{fires_path, schedules_path};
    use drust_headless::{OutputMode, SandboxMode};

    use super::*;

    /// 一段固定的 OpenAI 兼容流式响应：文本增量，然后带 usage 的 stop 帧。
    const HELLO_BODY: &str = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello \"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\n",
        "data: [DONE]\n\n"
    );

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "drust-desktop-schedule-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    // 固定时钟：所有时间断言都基于它，测试不读系统时间。
    fn fixed_clock(now: i64) -> Clock {
        Arc::new(move || now)
    }

    // 可推进的时钟：返回外部句柄，测试用它模拟「时间走到下一个槽位」。
    fn advancing_clock(start: i64) -> (Arc<AtomicI64>, Clock) {
        let shared = Arc::new(AtomicI64::new(start));
        let handle = Arc::clone(&shared);
        let clock: Clock = Arc::new(move || handle.load(Ordering::SeqCst));
        (shared, clock)
    }

    fn test_config(data_dir: &Path, base_url: &str) -> HeadlessConfig {
        HeadlessConfig {
            data_dir: data_dir.to_path_buf(),
            provider: "deepseek".to_string(),
            model: "test-model".to_string(),
            base_url: Some(base_url.to_string()),
            api_key: Some("test-key".to_string()),
            system: Some("be brief".to_string()),
            limits: BudgetLimits::default(),
            mode: OutputMode::Quiet,
            compaction: None,
            auto_title: false,
            approval: ApprovalMode::Allow,
            subagents: true,
            async_agents: false,
            plan_mode: false,
            goal_rounds: 1,
            price_input: None,
            price_output: None,
            mcp: true,
            preset: None,
            approver: None,
            asker: None,
            sandbox: SandboxMode::DangerFullAccess,
            workspace_diff: false,
            ptc: false,
            event_bus: None,
        }
    }

    // 轮询等待条件成立；超时直接 panic，避免测试挂死在 CI 上。
    fn wait_until(mut condition: impl FnMut() -> bool, what: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !condition() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn read_fire_records(path: &Path) -> Vec<serde_json::Value> {
        fs::read_to_string(path)
            .map(|text| {
                text.lines()
                    .map(|line| serde_json::from_str(line).expect("fire line json"))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn wait_for_records(path: &Path, expected: usize) -> Vec<serde_json::Value> {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let records = read_fire_records(path);
            if records.len() >= expected {
                return records;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {expected} fires, have {}",
                records.len()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn read_lines(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .expect("read session log")
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// 不真正跑 turn 的驱动，用于观察在跑登记与取消槽。
    struct IdleDriver {
        changes: Mutex<Vec<&'static str>>,
    }

    impl IdleDriver {
        fn new() -> Self {
            Self {
                changes: Mutex::new(Vec::new()),
            }
        }

        fn phases(&self) -> Vec<&'static str> {
            self.changes.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    #[async_trait]
    impl ScheduleDriver for IdleDriver {
        async fn run_fire(&self, _fire: &DueFire, _cancel: &CancelSlot) -> FireOutcome {
            FireOutcome::finished("", false)
        }

        fn schedules_changed(&self, change: &SchedulesChanged) {
            if let Ok(mut changes) = self.changes.lock() {
                changes.push(change.phase);
            }
        }

        fn sessions_changed(&self) {}
    }

    // ---- 后台轮的配置：无人值守，必须强制 Allow ----
    #[test]
    fn background_turns_cannot_ask_for_approval() {
        let dir = temp_dir("approval");
        let mut config = test_config(&dir, "http://127.0.0.1:1/v1");
        config.approval = ApprovalMode::Ask;
        let forced = background_config(config);
        assert_eq!(forced.approval, ApprovalMode::Allow);
        assert!(
            forced.approver.is_none(),
            "定时轮不挂交互审批者，避免弹框挂到超时"
        );
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 在跑标记、重叠防护与收尾事件 ----

    /// 把后台轮挡在「取配置」这一步的 runtime：用来确定性地观察在跑标记、重叠防护与事件。
    struct GatedRuntime {
        gate: Mutex<bool>,
        released: Condvar,
        changes: Mutex<Vec<SchedulesChanged>>,
        sessions: AtomicU64,
    }

    impl GatedRuntime {
        fn new() -> Self {
            Self {
                gate: Mutex::new(false),
                released: Condvar::new(),
                changes: Mutex::new(Vec::new()),
                sessions: AtomicU64::new(0),
            }
        }

        // 放行被挡住的这一轮；之后 `config` 返回 None，这一轮以错误收尾。
        fn release(&self) {
            if let Ok(mut open) = self.gate.lock() {
                *open = true;
                self.released.notify_all();
            }
        }

        fn phases(&self) -> Vec<&'static str> {
            self.changes
                .lock()
                .map(|changes| changes.iter().map(|change| change.phase).collect())
                .unwrap_or_default()
        }

        fn session_count(&self) -> u64 {
            self.sessions.load(Ordering::SeqCst)
        }
    }

    impl ScheduleRuntime for GatedRuntime {
        fn config(&self) -> Option<HeadlessConfig> {
            let Ok(mut open) = self.gate.lock() else {
                return None;
            };
            while !*open {
                match self.released.wait(open) {
                    Ok(guard) => open = guard,
                    Err(poisoned) => open = poisoned.into_inner(),
                }
            }
            None
        }

        fn schedules_changed(&self, change: &SchedulesChanged) {
            if let Ok(mut changes) = self.changes.lock() {
                changes.push(change.clone());
            }
        }

        fn sessions_changed(&self) {
            self.sessions.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_running_schedule_shows_up_and_never_overlaps_itself() {
        let dir = temp_dir("running-flag");
        let host = ScheduleHost::with_clock(&dir, fixed_clock(0));
        let schedule = host.create("beat", Some(2), None, None).expect("create");
        let runtime = Arc::new(GatedRuntime::new());
        let fires = host.tick(2);
        assert_eq!(fires.len(), 1);
        assert!(host.dispatch(runtime.clone(), fires[0].clone()));
        // 在跑标记立刻出现在列表里（设置面板据此显示「正在跑/取消」）。
        assert!(host.is_running(&schedule.id));
        assert!(host.list()[0].running);
        assert_eq!(host.running_ids(), vec![schedule.id.clone()]);
        // 同一任务上一轮没结束时，下一槽位直接跳过，不会叠出第二个 turn。
        assert!(!host.dispatch(runtime.clone(), fires[0].clone()));
        assert_eq!(host.running_ids().len(), 1);
        // 放行后这一轮以错误收尾：标记消失，并留下一条带原因的触发记录。
        runtime.release();
        wait_until(
            || !host.is_running(&schedule.id),
            "the gated turn to finish",
        );
        assert!(!host.list()[0].running);
        assert_eq!(runtime.phases(), vec!["started", "finished"]);
        let records = read_fire_records(&fires_path(&dir));
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["source"], serde_json::json!("schedule"));
        assert_eq!(records[0]["approval"], serde_json::json!("allow"));
        assert!(records[0]["error"]
            .as_str()
            .is_some_and(|error| error.contains("configuration")));
        assert_eq!(runtime.session_count(), 0, "出错的一轮没有新会话");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn canceling_a_running_schedule_requests_stop_for_the_turn() {
        let dir = temp_dir("cancel");
        let host = ScheduleHost::with_clock(&dir, fixed_clock(0));
        let schedule = host.create("beat", Some(60), None, None).expect("create");
        // 没有在跑的轮时什么都不做，也不算错误。
        assert!(!host.cancel(&schedule.id));
        let fires = host.tick(60);
        assert_eq!(fires.len(), 1);

        let driver = Arc::new(IdleDriver::new());
        let task = host
            .service
            .begin_dispatch(driver.clone(), fires[0].clone())
            .expect("dispatch");
        // 取消动作还没挂上（真实路径里 headless CancelToken 尚未绑定 loop）。
        assert!(!host.cancel(&schedule.id));
        let flag = Arc::new(AtomicBool::new(false));
        let flag_for_cancel = flag.clone();
        task.cancel_slot().attach(Arc::new(move || {
            flag_for_cancel.store(true, Ordering::SeqCst);
            true
        }));
        assert!(host.cancel(&schedule.id));
        assert!(flag.load(Ordering::SeqCst), "取消标志被置位");
        assert!(!host.cancel("sch-missing"));

        tauri::async_runtime::spawn(task.run());
        wait_until(
            || !host.is_running(&schedule.id),
            "the cancelled schedule turn to settle",
        );
        assert_eq!(driver.phases(), vec!["started", "finished"]);
        assert_eq!(read_fire_records(&fires_path(&dir)).len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn list_marks_running_schedules_and_never_persists_the_flag() {
        let dir = temp_dir("list-running");
        let host = ScheduleHost::with_clock(&dir, fixed_clock(0));
        let schedule = host.create("beat", Some(60), None, None).expect("create");
        assert!(!host.list()[0].running);
        let fires = host.tick(60);
        let driver = Arc::new(IdleDriver::new());
        let task = host
            .service
            .begin_dispatch(driver.clone(), fires[0].clone())
            .expect("dispatch");
        let listed = host.list().into_iter().next().expect("listed");
        assert!(listed.running);
        let json = serde_json::to_value(&listed).expect("json");
        assert_eq!(json["running"], serde_json::json!(true));
        // `running` 只是列表装饰：它不进 schedules.json。
        let text = fs::read_to_string(schedules_path(&dir)).expect("table");
        assert!(!text.contains("running"), "running must not be persisted");
        tauri::async_runtime::spawn(task.run());
        wait_until(
            || !host.is_running(&schedule.id),
            "the idle schedule turn to settle",
        );
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 真实 ticker 集成：到点 → 新会话 → 落盘 → 事件 ----

    /// 只回固定 SSE 的本地假 server；测试结束由 Drop 停线程，不访问外网。
    struct FakeServer {
        base_url: String,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl FakeServer {
        fn start(body: &'static str) -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let address = listener.local_addr().expect("addr");
            listener.set_nonblocking(true).expect("nonblocking");
            let stop = Arc::new(AtomicBool::new(false));
            let stop_for_thread = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                while !stop_for_thread.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            socket.set_nonblocking(false).expect("blocking");
                            if !read_request(&mut socket) {
                                continue;
                            }
                            let response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = socket.write_all(response.as_bytes());
                            let _ = socket.flush();
                            let _ = socket.shutdown(std::net::Shutdown::Both);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                base_url: format!("http://{address}/v1"),
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for FakeServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    // 读完一个 HTTP 请求（含 body）再回包，避免客户端还在写时连接已被关闭。
    fn read_request(socket: &mut std::net::TcpStream) -> bool {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match socket.read(&mut chunk) {
                Ok(0) => return false,
                Ok(read) => {
                    buffer.extend_from_slice(&chunk[..read]);
                    if request_is_complete(&buffer) {
                        return true;
                    }
                }
                Err(_) => return false,
            }
        }
    }

    fn request_is_complete(buffer: &[u8]) -> bool {
        let text = String::from_utf8_lossy(buffer);
        let Some(head_end) = text.find("\r\n\r\n") else {
            return false;
        };
        let length = text[..head_end]
            .lines()
            .find_map(|line| line.strip_prefix("Content-Length: "))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        buffer.len() >= head_end + 4 + length
    }

    /// 真实跑后台轮、并把事件记进内存的 runtime：配置指向本地假 server。
    struct RecordingRuntime {
        config: Option<HeadlessConfig>,
        changes: Mutex<Vec<SchedulesChanged>>,
        sessions: AtomicU64,
    }

    impl RecordingRuntime {
        fn new(config: HeadlessConfig) -> Self {
            Self {
                config: Some(config),
                changes: Mutex::new(Vec::new()),
                sessions: AtomicU64::new(0),
            }
        }

        fn phases(&self) -> Vec<&'static str> {
            self.changes
                .lock()
                .map(|changes| changes.iter().map(|change| change.phase).collect())
                .unwrap_or_default()
        }

        fn session_count(&self) -> u64 {
            self.sessions.load(Ordering::SeqCst)
        }
    }

    impl ScheduleRuntime for RecordingRuntime {
        fn config(&self) -> Option<HeadlessConfig> {
            self.config.clone()
        }

        fn schedules_changed(&self, change: &SchedulesChanged) {
            if let Ok(mut changes) = self.changes.lock() {
                changes.push(change.clone());
            }
        }

        fn sessions_changed(&self) {
            self.sessions.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_two_second_schedule_fires_twice_in_five_seconds_with_a_fast_tick() {
        let dir = temp_dir("ticker");
        let server = FakeServer::start(HELLO_BODY);
        let (clock_value, clock) = advancing_clock(0);
        let host = ScheduleHost::with_clock(&dir, clock);
        let schedule = host.create("beat", Some(2), None, None).expect("create");
        assert_eq!(schedule.next_at, Some(2));
        let runtime = Arc::new(RecordingRuntime::new(test_config(&dir, &server.base_url)));
        // 10ms 的 tick 让「五秒」在几百毫秒内走完；时钟仍是注入的，不依赖真实时间。
        host.start_with(Duration::from_millis(10), runtime.clone());
        clock_value.store(2, Ordering::SeqCst);
        let first = wait_for_records(&fires_path(&dir), 1);
        assert_eq!(first[0]["scheduledFor"], serde_json::json!(2));
        // 等这一轮收尾再推进下一格，免得测试自己撞出重叠防护。
        clock_value.store(4, Ordering::SeqCst);
        let _ = wait_for_records(&fires_path(&dir), 2);
        // 5 秒内只有 2s 与 4s 两个槽位；再让 ticker 转几十圈也不该多出触发。
        clock_value.store(5, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
        host.stop();
        wait_until(
            || runtime.session_count() == 2,
            "both scheduled turns to report finished",
        );
        let records = read_fire_records(&fires_path(&dir));
        assert_eq!(
            records.len(),
            2,
            "five injected seconds only hold the 2s and 4s slots: {records:#?}"
        );
        for (index, record) in records.iter().enumerate() {
            assert_eq!(record["schedule"], serde_json::json!(schedule.id));
            assert_eq!(record["missed"], serde_json::json!(0));
            assert_eq!(record["source"], serde_json::json!("schedule"));
            assert_eq!(record["approval"], serde_json::json!("allow"));
            assert_eq!(record["canceled"], serde_json::json!(false));
            assert!(record.get("error").is_none(), "no error: {record}");
            assert_eq!(
                record["scheduledFor"],
                serde_json::json!((index as i64 + 1) * 2)
            );
        }
        let first_session = records[0]["session"].as_str().expect("session").to_string();
        let second_session = records[1]["session"].as_str().expect("session").to_string();
        assert!(!first_session.is_empty() && !second_session.is_empty());
        assert_ne!(first_session, second_session, "每次触发都是新会话");
        // 每个会话日志：header 标记来源 schedule，第一条事件是 model.selected，
        // 第二条是 schedule.fired（由 run_scheduled_turn 在 turn 收尾后追加）。
        for (id, scheduled_for) in [(&first_session, 2), (&second_session, 4)] {
            let (_, path) = drust_headless::session_path(&dir, id).expect("session path");
            let lines = read_lines(&path);
            let header: serde_json::Value = serde_json::from_str(&lines[0]).expect("header json");
            assert_eq!(header["type"], serde_json::json!("session"));
            assert_eq!(header["origin"], serde_json::json!("schedule"));
            assert!(
                lines[1].contains("\"type\":\"model.selected\""),
                "model.selected 是第一条事件: {}",
                lines[1]
            );
            let fired: serde_json::Value = serde_json::from_str(&lines[2]).expect("fired json");
            assert_eq!(fired["type"], serde_json::json!("schedule.fired"));
            // 事件载荷嵌在 data 下，字段名保持 drust-session 的 snake_case wire 格式。
            assert_eq!(fired["data"]["schedule"], serde_json::json!(schedule.id));
            assert_eq!(
                fired["data"]["scheduled_for"],
                serde_json::json!(scheduled_for)
            );
            assert!(
                lines
                    .iter()
                    .any(|line| line.contains("\"type\":\"run.finished\"")),
                "turn finished in the session log"
            );
        }
        assert_eq!(
            runtime.phases(),
            vec!["started", "finished", "started", "finished"]
        );
        assert!(host.running_ids().is_empty());
        assert!(!host.list()[0].running);
        let _ = fs::remove_dir_all(dir);
    }
}
