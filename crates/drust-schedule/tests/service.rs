//! `ScheduleService` 的契约测试：先持久化再触发、重叠防护、取消、触发审计与收尾通知。
//!
//! 用注入时钟与记录型 [`ScheduleDriver`] 跑真实触发编排，不启动窗口、不访问网络。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use drust_schedule::{
    fires_path, schedules_path, CancelSlot, Clock, DueFire, FireOutcome, Schedule, ScheduleDriver,
    ScheduleService, ScheduleStore, SchedulesChanged,
};
use futures::executor::block_on;

fn fixed_clock(now: i64) -> Clock {
    Arc::new(move || now)
}

fn read_fire_records(dir: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(fires_path(dir))
        .map(|text| {
            text.lines()
                .map(|line| serde_json::from_str(line).expect("fire line json"))
                .collect()
        })
        .unwrap_or_default()
}

/// 记录事件与执行时任务表快照的驱动；结果由测试预设。
struct RecordingDriver {
    data_dir: PathBuf,
    outcome: FireOutcome,
    changes: Mutex<Vec<SchedulesChanged>>,
    sessions: AtomicU64,
    seen: Mutex<Vec<Vec<Schedule>>>,
}

impl RecordingDriver {
    fn new(data_dir: &Path, outcome: FireOutcome) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            outcome,
            changes: Mutex::new(Vec::new()),
            sessions: AtomicU64::new(0),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn phases(&self) -> Vec<&'static str> {
        self.changes
            .lock()
            .expect("changes")
            .iter()
            .map(|change| change.phase)
            .collect()
    }

    fn changes(&self) -> Vec<SchedulesChanged> {
        self.changes.lock().expect("changes").clone()
    }

    fn sessions(&self) -> u64 {
        self.sessions.load(Ordering::SeqCst)
    }

    fn seen_tables(&self) -> Vec<Vec<Schedule>> {
        self.seen.lock().expect("seen").clone()
    }
}

#[async_trait]
impl ScheduleDriver for RecordingDriver {
    async fn run_fire(&self, _fire: &DueFire, _cancel: &CancelSlot) -> FireOutcome {
        // 记录进入执行器时磁盘上的任务表，用于验证「先持久化再触发」。
        let table = ScheduleStore::load_at(&self.data_dir, 0);
        self.seen
            .lock()
            .expect("seen")
            .push(table.schedules().to_vec());
        self.outcome.clone()
    }

    fn schedules_changed(&self, change: &SchedulesChanged) {
        self.changes.lock().expect("changes").push(change.clone());
    }

    fn sessions_changed(&self) {
        self.sessions.fetch_add(1, Ordering::SeqCst);
    }
}

/// 触发编排的完整顺序：占位 → 开始通知 → 执行器（此时任务表已落盘）→ 审计 →
/// 解除占位 → 收尾通知 → 会话列表刷新。
#[test]
fn a_due_schedule_persists_before_the_driver_runs_and_records_the_fire() {
    let dir = tempfile::tempdir().expect("temp dir");
    let service = ScheduleService::with_clock(dir.path(), fixed_clock(0));
    let schedule = service
        .create("beat", Some(10), None, None)
        .expect("create");
    assert_eq!(schedule.next_at, Some(10));

    // now=35：10、20、30 三个槽位到期，只补跑一次并记 2 次跳过。
    let fires = service.tick(35);
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0].scheduled_for, 10);
    assert_eq!(fires[0].missed, 2);
    // `take_due` 在返回前就把 last_fired / next_at 落盘。
    let persisted = ScheduleStore::load_at(dir.path(), 0);
    assert_eq!(persisted.schedules()[0].last_fired, Some(35));
    assert_eq!(persisted.schedules()[0].next_at, Some(45));

    let driver = Arc::new(RecordingDriver::new(
        dir.path(),
        FireOutcome::finished("sess-1", false),
    ));
    let task = service
        .begin_dispatch(driver.clone(), fires[0].clone())
        .expect("dispatch");
    // 占位立刻可见，第二次 dispatch 被重叠防护挡下。
    assert!(service.is_running(&schedule.id));
    assert!(service.list()[0].running);
    assert_eq!(service.running_ids(), vec![schedule.id.clone()]);
    assert!(service
        .begin_dispatch(driver.clone(), fires[0].clone())
        .is_none());
    assert_eq!(driver.phases(), vec!["started"]);

    block_on(task.run());

    // 执行器看到的任务表已经记录了触发，且错过的槽位被合并成一次。
    let seen = driver.seen_tables();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0][0].last_fired, Some(35));
    assert_eq!(seen[0][0].next_at, Some(45));

    assert!(!service.is_running(&schedule.id));
    assert!(!service.list()[0].running);
    assert_eq!(driver.phases(), vec!["started", "finished"]);
    assert_eq!(driver.sessions(), 1);
    let changes = driver.changes();
    assert!(changes[0].session.is_none() && changes[0].error.is_none());
    assert_eq!(changes[1].schedule, schedule.id);
    assert_eq!(changes[1].session.as_deref(), Some("sess-1"));
    assert!(changes[1].error.is_none());
    assert_eq!(changes[1].source, "schedule");

    // 触发审计一行：来源 schedule、审批 allow、未取消、无错误。
    let records = read_fire_records(dir.path());
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["type"], serde_json::json!("schedule.fired"));
    assert_eq!(record["schedule"], serde_json::json!(schedule.id));
    assert_eq!(record["session"], serde_json::json!("sess-1"));
    assert_eq!(record["scheduledFor"], serde_json::json!(10));
    assert_eq!(record["missed"], serde_json::json!(2));
    assert_eq!(record["source"], serde_json::json!("schedule"));
    assert_eq!(record["approval"], serde_json::json!("allow"));
    assert_eq!(record["canceled"], serde_json::json!(false));
    assert!(record.get("error").is_none(), "no error: {record}");
    assert!(record["firedAt"].as_i64().is_some());

    // 同一槽位不会被再次触发。
    assert!(service.tick(35).is_empty());
    assert_eq!(service.list()[0].last_fired, Some(35));
}

/// 失败的一轮照样留审计与收尾事件，但没有新会话，所以不刷新侧栏。
#[test]
fn a_failed_fire_is_recorded_without_refreshing_sessions() {
    let dir = tempfile::tempdir().expect("temp dir");
    let service = ScheduleService::with_clock(dir.path(), fixed_clock(0));
    let schedule = service
        .create("beat", Some(60), None, None)
        .expect("create");
    let fires = service.tick(60);
    assert_eq!(fires.len(), 1);

    let driver = Arc::new(RecordingDriver::new(
        dir.path(),
        FireOutcome::failed("no configuration"),
    ));
    let task = service
        .begin_dispatch(driver.clone(), fires[0].clone())
        .expect("dispatch");
    block_on(task.run());

    assert!(!service.is_running(&schedule.id));
    assert_eq!(driver.phases(), vec!["started", "finished"]);
    assert_eq!(driver.sessions(), 0, "出错的一轮没有新会话");
    let changes = driver.changes();
    assert!(changes[1].session.is_none());
    assert_eq!(changes[1].error.as_deref(), Some("no configuration"));

    let records = read_fire_records(dir.path());
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["session"], serde_json::json!(""));
    assert_eq!(records[0]["error"], serde_json::json!("no configuration"));
    assert_eq!(records[0]["source"], serde_json::json!("schedule"));
    assert_eq!(records[0]["approval"], serde_json::json!("allow"));
}

/// 取消只通过挂到取消槽上的动作生效；没有在跑的轮或动作还没挂上时不算错误。
#[test]
fn canceling_a_running_schedule_uses_the_attached_action() {
    let dir = tempfile::tempdir().expect("temp dir");
    let service = ScheduleService::with_clock(dir.path(), fixed_clock(0));
    let schedule = service
        .create("beat", Some(60), None, None)
        .expect("create");
    let fires = service.tick(60);
    assert_eq!(fires.len(), 1);

    let driver = Arc::new(RecordingDriver::new(
        dir.path(),
        FireOutcome::finished("sess-cancel", false),
    ));
    let task = service
        .begin_dispatch(driver.clone(), fires[0].clone())
        .expect("dispatch");
    // 动作尚未挂上：取消返回 false，但对在跑的轮不产生副作用。
    assert!(!service.cancel(&schedule.id));

    let flag = Arc::new(AtomicBool::new(false));
    let flag_for_cancel = flag.clone();
    task.cancel_slot().attach(Arc::new(move || {
        flag_for_cancel.store(true, Ordering::SeqCst);
        true
    }));
    assert!(service.cancel(&schedule.id));
    assert!(flag.load(Ordering::SeqCst), "取消动作被调用");
    assert!(!service.cancel("sch-missing"));

    block_on(task.run());
    assert!(!service.is_running(&schedule.id));
    assert_eq!(read_fire_records(dir.path()).len(), 1);
}

/// 删除在跑的任务会先请求停掉它，再清掉任务表。
#[test]
fn deleting_a_running_schedule_cancels_the_turn() {
    let dir = tempfile::tempdir().expect("temp dir");
    let service = ScheduleService::with_clock(dir.path(), fixed_clock(0));
    let schedule = service
        .create("beat", Some(60), None, None)
        .expect("create");
    let fires = service.tick(60);
    let driver = Arc::new(RecordingDriver::new(
        dir.path(),
        FireOutcome::finished("sess-delete", false),
    ));
    let task = service
        .begin_dispatch(driver.clone(), fires[0].clone())
        .expect("dispatch");
    let flag = Arc::new(AtomicBool::new(false));
    let flag_for_cancel = flag.clone();
    task.cancel_slot().attach(Arc::new(move || {
        flag_for_cancel.store(true, Ordering::SeqCst);
        true
    }));

    assert!(service.delete(&schedule.id).expect("delete"));
    assert!(flag.load(Ordering::SeqCst), "删除前先请求取消");
    assert!(service.list().is_empty());
    assert!(!service.delete(&schedule.id).expect("delete again"));

    block_on(task.run());
    assert!(!service.is_running(&schedule.id));
}

/// 服务把增删改查按注入时钟写进任务表；重启（重新载入）后状态一致。
#[test]
fn the_service_writes_changes_through_to_the_table_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let service = ScheduleService::with_clock(dir.path(), fixed_clock(0));
    let created = service
        .create("ping", Some(60), None, None)
        .expect("create");
    assert_eq!(created.next_at, Some(60));
    let raw = std::fs::read_to_string(schedules_path(dir.path())).expect("table file");
    assert!(raw.contains(&created.id), "table persisted to disk");

    let updated = service
        .update(&created.id, "pong", Some(30), None, None)
        .expect("update");
    assert_eq!(updated.prompt, "pong");
    assert_eq!(updated.next_at, Some(30));

    let paused = service.toggle(&created.id, Some(true)).expect("pause");
    assert!(paused.paused);
    assert_eq!(paused.next_at, None);

    let reloaded = ScheduleStore::load_at(dir.path(), 0);
    assert_eq!(reloaded.schedules().len(), 1);
    assert_eq!(reloaded.schedules()[0].prompt, "pong");
    assert!(reloaded.schedules()[0].paused);
    assert_eq!(reloaded.schedules()[0].next_at, None);

    assert!(service.delete(&created.id).expect("delete"));
    let reloaded = ScheduleStore::load_at(dir.path(), 0);
    assert!(reloaded.schedules().is_empty());
}
