//! 计划任务宿主：一张小型 JSON 表，加上驱动它的 30s 定时器。
//!
//! 任务存于 `<data_dir>/schedules.json`，时间戳一律是 Unix 纪元起的 UTC 秒；这些类型同时
//! 跨 Tauri IPC 进入设置对话框，因此字段都按 camelCase 序列化。
//!
//! 定时器是唯一写入者：到点后先记录 `last_fired` 和重算的 `next_at`，再启动这一轮，避免
//! 启动期间第二次 tick 重复触发；错过的多次只合并成一次补跑，跳过数记入 `missed`。这里没有
//! 操作系统级调度，任务仅在桌面应用运行时触发，`start`/`stop` 把这一生命周期绑定到窗口。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::state::AppState;

/// 数据目录下存放任务表的文件名。
const SCHEDULES_FILE: &str = "schedules.json";
/// 桌面端自有的触发关联日志；会话事件枚举里没有 schedule 类型。
const FIRES_FILE: &str = "schedule-fires.jsonl";
/// 定时器扫描到期条目的间隔。
const TICK: Duration = Duration::from_secs(30);
/// 一天的秒数，用于把 UTC 时间戳归到当天零点。
const SECS_PER_DAY: i64 = 86_400;
/// 进程内自增序号，保证同一秒内新建的任务 id 也不重复。
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// 当前 UTC 时间，取整到秒；系统时钟异常时钳到 i64 边界或 0。
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// 数据目录里任务表的路径。
pub fn schedules_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SCHEDULES_FILE)
}

/// 数据目录里触发日志的路径。
pub fn fires_path(data_dir: &Path) -> PathBuf {
    data_dir.join(FIRES_FILE)
}

/// 一条计划任务。
///
/// `every_secs`（固定间隔）与 `at`（UTC 的每日 `HH:MM`）恰好设置一个。`next_at` 存在时是
/// 权威值：`None` 表示任务已暂停或尚未计算。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    /// 任务 id，形如 `sch-<十六进制时间戳>-<序号>`。
    pub id: String,
    /// 到点后发给模型的一轮提示词。
    pub prompt: String,
    #[serde(default)]
    /// 固定间隔（秒）；与 `at` 互斥。
    pub every_secs: Option<u64>,
    #[serde(default)]
    /// 每日触发时刻（规范化的 UTC `HH:MM`）；与 `every_secs` 互斥。
    pub at: Option<String>,
    #[serde(default)]
    /// 是否暂停；暂停时不计算 `next_at`，也不会触发。
    pub paused: bool,
    #[serde(default)]
    /// 最近一次真实触发时间（UTC 秒），仅用于展示。
    pub last_fired: Option<i64>,
    #[serde(default)]
    /// 下一次应触发时间（UTC 秒）；`None` 表示暂停或尚未计算。
    pub next_at: Option<i64>,
}

impl Schedule {
    // 计算严格晚于 `base` 的下一次触发时刻。间隔型按自身长度前进；每日型跳到下一个
    // 匹配日（绝不含当天），这样刚记录过的槽位不会被再触发一次。
    fn next_after(&self, base: i64) -> Option<i64> {
        if self.paused {
            return None;
        }
        if let Some(every) = self.every_secs {
            let step = i64::try_from(every).ok()?;
            return Some(base.saturating_add(step));
        }
        let at = self.at.as_deref().and_then(|value| parse_at(value).ok())?;
        let day_start = base - base.rem_euclid(SECS_PER_DAY);
        let mut candidate = day_start.saturating_add(i64::from(at));
        if candidate <= base {
            candidate = candidate.saturating_add(SECS_PER_DAY);
        }
        Some(candidate)
    }

    // 按存储字段和 `now` 重算 `next_at`。
    fn compute_next_at(&self, now: i64) -> Option<i64> {
        if self.paused {
            return None;
        }
        let base = self.last_fired.unwrap_or(now);
        self.next_after(base)
    }

    // 判断 `now` 时是否到期，并算出从 `next_at` 到现在跳过了几个槽位。
    fn due_parts(&self, now: i64) -> Option<(i64, u32)> {
        if self.paused {
            return None;
        }
        let scheduled_for = self.next_at.or_else(|| self.compute_next_at(now))?;
        if scheduled_for > now {
            return None;
        }
        let period = self
            .every_secs
            .and_then(|every| i64::try_from(every).ok())
            .unwrap_or(SECS_PER_DAY)
            .max(1);
        let missed = (now - scheduled_for) / period;
        Some((scheduled_for, u32::try_from(missed).unwrap_or(u32::MAX)))
    }

    // 在启动这一轮之前先记录触发：`last_fired` 与新的 `next_at` 一起写，供去重和展示。
    fn mark_fired(&mut self, now: i64) {
        self.last_fired = Some(now);
        self.next_at = self.next_after(now);
    }
}

/// 一条到期待触发的任务快照，连同它对应的槽位，供定时器启动这一轮。
#[derive(Debug, Clone)]
pub struct DueFire {
    /// 到期时的任务副本。
    pub schedule: Schedule,
    /// 这次补跑代表的槽位时间。
    pub scheduled_for: i64,
    /// 除正在补跑的一次之外，被跳过的槽位次数。
    pub missed: u32,
}

/// JSON 任务表。文件缺失或损坏时按空表读取，而不是让窗口启动失败。
pub struct ScheduleStore {
    path: PathBuf,
    schedules: Vec<Schedule>,
}

impl ScheduleStore {
    /// 为 `data_dir` 载入任务表，并补算缺失的下次触发时间。
    ///
    /// 读不到或解析不了只打日志并退回空表：一次性的文件问题不应让设置窗口打不开。
    pub fn load(data_dir: &Path) -> Self {
        let path = schedules_path(data_dir);
        let mut schedules: Vec<Schedule> = match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(table) => table,
                Err(err) => {
                    eprintln!("[drust-desktop] cannot read {}: {err}", path.display());
                    Vec::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => {
                eprintln!("[drust-desktop] cannot read {}: {err}", path.display());
                Vec::new()
            }
        };
        let now = now_secs();
        for schedule in &mut schedules {
            if schedule.paused {
                schedule.next_at = None;
            } else if schedule.next_at.is_none() {
                schedule.next_at = schedule.compute_next_at(now);
            }
        }
        Self { path, schedules }
    }

    /// 按插入顺序返回全部任务。
    pub fn schedules(&self) -> &[Schedule] {
        &self.schedules
    }

    /// 新增一条任务；`every_secs` 与 `at` 互斥。
    ///
    /// 校验失败返回可直接展示给前端的错误文案。
    pub fn create(
        &mut self,
        prompt: &str,
        every_secs: Option<u64>,
        at: Option<String>,
        now: i64,
    ) -> Result<Schedule, String> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err("a schedule needs a prompt".to_string());
        }
        let (every_secs, at) = match (every_secs, at) {
            (Some(_), Some(_)) => {
                return Err("a schedule is either an interval or a time of day".to_string())
            }
            (None, None) => return Err("a schedule needs an interval or a time of day".to_string()),
            (Some(every), None) => {
                if every == 0 {
                    return Err("an interval must be at least one second".to_string());
                }
                (Some(every), None)
            }
            (None, Some(at)) => (None, Some(normalize_at(&at)?)),
        };
        let mut schedule = Schedule {
            id: new_id(now),
            prompt: prompt.to_string(),
            every_secs,
            at,
            paused: false,
            last_fired: None,
            next_at: None,
        };
        schedule.next_at = schedule.compute_next_at(now);
        self.schedules.push(schedule.clone());
        self.persist()?;
        Ok(schedule)
    }

    /// 暂停、恢复，或以 `None` 翻转一条任务。
    ///
    /// 恢复不会补跑暂停期间的槽位：下次触发从 now 算起，`last_fired` 仍保留最后一次真实
    /// 运行时间供展示。
    pub fn toggle(&mut self, id: &str, paused: Option<bool>, now: i64) -> Result<Schedule, String> {
        let schedule = self
            .schedules
            .iter_mut()
            .find(|schedule| schedule.id == id)
            .ok_or_else(|| "unknown schedule".to_string())?;
        schedule.paused = paused.unwrap_or(!schedule.paused);
        schedule.next_at = if schedule.paused {
            None
        } else {
            schedule.next_after(now)
        };
        let saved = schedule.clone();
        self.persist()?;
        Ok(saved)
    }

    /// 删除一条任务，返回 id 是否存在。
    pub fn delete(&mut self, id: &str) -> Result<bool, String> {
        let before = self.schedules.len();
        self.schedules.retain(|schedule| schedule.id != id);
        if self.schedules.len() == before {
            return Ok(false);
        }
        self.persist()?;
        Ok(true)
    }

    /// 把所有到期任务标记为已触发并返回。
    ///
    /// 在调用方 spawn 任何一轮之前先持久化，因此标记与触发之间崩溃也不会重复跑同一个槽位。
    pub fn take_due(&mut self, now: i64) -> Vec<DueFire> {
        let mut fires = Vec::new();
        for schedule in &mut self.schedules {
            if let Some((scheduled_for, missed)) = schedule.due_parts(now) {
                schedule.mark_fired(now);
                fires.push(DueFire {
                    schedule: schedule.clone(),
                    scheduled_for,
                    missed,
                });
            }
        }
        if !fires.is_empty() {
            if let Err(err) = self.persist() {
                eprintln!("[drust-desktop] cannot persist schedules: {err}");
            }
        }
        fires
    }

    // 原子写表：先写同目录临时文件再 rename，中途崩溃不会留下半截 JSON。
    fn persist(&self) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir).map_err(|err| {
                format!("cannot create the data directory {}: {err}", dir.display())
            })?;
        }
        let text = serde_json::to_string_pretty(&self.schedules)
            .map_err(|err| format!("cannot encode the schedule table: {err}"))?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, text.as_bytes())
            .map_err(|err| format!("cannot write {}: {err}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .map_err(|err| format!("cannot replace {}: {err}", self.path.display()))?;
        Ok(())
    }
}

/// 进程内唯一的任务表与定时器所有权。
pub struct ScheduleHost {
    store: Mutex<ScheduleStore>,
    shutdown: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
}

impl ScheduleHost {
    /// 载入任务表，并先让定时器保持停止。
    pub fn new(data_dir: &Path) -> Self {
        Self {
            store: Mutex::new(ScheduleStore::load(data_dir)),
            shutdown: Mutex::new(None),
        }
    }

    /// 按插入顺序返回全部任务。
    pub fn list(&self) -> Vec<Schedule> {
        self.lock()
            .map(|store| store.schedules().to_vec())
            .unwrap_or_default()
    }

    /// 新增一条任务；见 [`ScheduleStore::create`]。
    pub fn create(
        &self,
        prompt: &str,
        every_secs: Option<u64>,
        at: Option<String>,
    ) -> Result<Schedule, String> {
        let mut store = self
            .lock()
            .map_err(|_| "the schedule table is unavailable".to_string())?;
        store.create(prompt, every_secs, at, now_secs())
    }

    /// 暂停或恢复一条任务；`None` 翻转当前状态。
    pub fn toggle(&self, id: &str, paused: Option<bool>) -> Result<Schedule, String> {
        let mut store = self
            .lock()
            .map_err(|_| "the schedule table is unavailable".to_string())?;
        store.toggle(id, paused, now_secs())
    }

    /// 删除一条任务，返回 id 是否存在。
    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let mut store = self
            .lock()
            .map_err(|_| "the schedule table is unavailable".to_string())?;
        store.delete(id)
    }

    /// 把到期任务标记为已触发；暴露给定时器与测试。
    pub fn tick(&self, now: i64) -> Vec<DueFire> {
        self.lock()
            .map(|mut store| store.take_due(now))
            .unwrap_or_default()
    }

    /// 启动 30s 定时器；已有定时器会先停掉。
    ///
    /// 停机通过 watch 通道实现：旧循环看到通道关闭或收到 true 就退出。
    pub fn start(&self, app: AppHandle) {
        self.stop();
        let (tx, mut rx) = tokio::sync::watch::channel(false);
        if let Ok(mut slot) = self.shutdown.lock() {
            *slot = Some(tx);
        }
        tauri::async_runtime::spawn(async move {
            let mut ticker = tokio::time::interval(TICK);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() || *rx.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        let due = app.state::<AppState>().schedules().tick(now_secs());
                        for fire in due {
                            eprintln!(
                                "[drust-desktop] schedule {} is due (missed {})",
                                fire.schedule.id, fire.missed
                            );
                            fire_schedule(&app, fire.schedule, fire.scheduled_for, fire.missed);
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

    // 锁中毒统一映射为空错误，由调用方转成“任务表不可用”，不把 PoisonError 漏给 IPC。
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, ScheduleStore>, ()> {
        self.store.lock().map_err(|_| ())
    }
}

/// 启动一次计划好的对话轮次；ticker 不会等待模型调用，因此不会被卡住。
fn fire_schedule(app: &AppHandle, schedule: Schedule, scheduled_for: i64, missed: u32) {
    let Some(config) = app.state::<AppState>().config() else {
        eprintln!(
            "[drust-desktop] schedule {} fired without a configuration",
            schedule.id
        );
        return;
    };
    let data_dir = app.state::<AppState>().data_dir().clone();
    tauri::async_runtime::spawn(async move {
        let prompt = schedule.prompt.clone();
        let record = match drust_headless::run_scheduled_turn(
            &config,
            &prompt,
            &schedule.id,
            scheduled_for,
            missed,
        )
        .await
        {
            Ok(outcome) => FireRecord {
                kind: "schedule.fired",
                schedule: schedule.id.clone(),
                session: outcome.session_id.clone(),
                scheduled_for,
                missed,
                fired_at: now_secs(),
                error: None,
            },
            Err(err) => FireRecord {
                kind: "schedule.fired",
                schedule: schedule.id.clone(),
                session: String::new(),
                scheduled_for,
                missed,
                fired_at: now_secs(),
                error: Some(err.to_string()),
            },
        };
        eprintln!(
            "[drust-desktop] schedule {} -> session {:?} (missed {})",
            record.schedule, record.session, record.missed
        );
        append_fire(&data_dir, &record);
    });
}

/// 触发关联日志的一行。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FireRecord {
    #[serde(rename = "type")]
    kind: &'static str,
    schedule: String,
    session: String,
    scheduled_for: i64,
    missed: u32,
    fired_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

// 追加一行 JSONL；日志写失败只打到 stderr，不影响已经跑完的那一轮。
fn append_fire(data_dir: &Path, record: &FireRecord) {
    if let Err(err) = fs::create_dir_all(data_dir) {
        eprintln!(
            "[drust-desktop] cannot create the data directory {}: {err}",
            data_dir.display()
        );
        return;
    }
    let path = fires_path(data_dir);
    let mut file = match fs::OpenOptions::new().create(true).append(true).open(&path) {
        Ok(file) => file,
        Err(err) => {
            eprintln!("[drust-desktop] cannot open {}: {err}", path.display());
            return;
        }
    };
    match serde_json::to_string(record) {
        Ok(line) => {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
        Err(err) => eprintln!("[drust-desktop] cannot encode a schedule fire: {err}"),
    }
}

/// 把 `HH:MM` 解析成午夜之后的秒数。
///
/// 错误文案固定，可直接展示给用户。
fn parse_at(value: &str) -> Result<u32, String> {
    let trimmed = value.trim();
    let (hour, minute) = trimmed
        .split_once(':')
        .ok_or_else(|| "a time of day must look like HH:MM".to_string())?;
    if minute.contains(':') {
        return Err("a time of day must look like HH:MM".to_string());
    }
    let hour: u32 = hour
        .parse()
        .map_err(|_| "a time of day must look like HH:MM".to_string())?;
    let minute: u32 = minute
        .parse()
        .map_err(|_| "a time of day must look like HH:MM".to_string())?;
    if hour > 23 || minute > 59 {
        return Err("a time of day must be between 00:00 and 23:59".to_string());
    }
    Ok(hour * 3600 + minute * 60)
}

/// 存储时刻的规范 `HH:MM` 形式（去空格、补零）。
fn normalize_at(value: &str) -> Result<String, String> {
    let secs = parse_at(value)?;
    Ok(format!("{:02}:{:02}", secs / 3600, (secs % 3600) / 60))
}

// id 用十六进制时间戳加进程内序号，避免同一秒内冲突，也不依赖随机数生成器。
fn new_id(now: i64) -> String {
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!("sch-{:x}-{seq:x}", now.max(0))
}

#[cfg(test)]
mod tests {
    //! 计划表读写的单元测试：计算、校验、暂停、错过合并、持久化与损坏文件。
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "drust-desktop-schedule-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn store(tag: &str) -> (PathBuf, ScheduleStore) {
        let dir = temp_dir(tag);
        let store = ScheduleStore::load(&dir);
        (dir, store)
    }

    // ---- next_at 计算 ----
    #[test]
    fn next_at_for_an_interval_counts_from_now() {
        let (dir, mut store) = store("interval");
        let schedule = store.create("ping", Some(60), None, 1_000).expect("create");
        assert_eq!(schedule.next_at, Some(1_060));
        assert_eq!(schedule.every_secs, Some(60));
        assert_eq!(schedule.at, None);
        assert!(!schedule.paused);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn next_at_for_a_daily_time_rolls_to_tomorrow() {
        let (dir, mut store) = store("daily");
        // 基准 00:00 UTC → 当天 09:00。
        let schedule = store
            .create("standup", None, Some("09:00".to_string()), 0)
            .expect("create");
        assert_eq!(schedule.next_at, Some(32_400));
        // 基准 10:00 UTC → 下一个匹配槽位已是明天。
        let later = store
            .create("later", None, Some("9:5".to_string()), 36_000)
            .expect("create");
        assert_eq!(later.at.as_deref(), Some("09:05"));
        // 09:05 是当天第 32_700 秒，基准 10:00 已越过它。
        assert_eq!(later.next_at, Some(32_700 + SECS_PER_DAY));
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 参数校验 ----
    #[test]
    fn invalid_schedules_are_rejected() {
        let (dir, mut store) = store("invalid");
        assert!(store.create("   ", Some(60), None, 0).is_err());
        assert!(store
            .create("both", Some(60), Some("09:00".into()), 0)
            .is_err());
        assert!(store.create("neither", None, None, 0).is_err());
        assert!(store.create("zero", Some(0), None, 0).is_err());
        assert!(store
            .create("bad time", None, Some("09:75".into()), 0)
            .is_err());
        assert!(store.schedules().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 暂停与恢复 ----
    #[test]
    fn paused_schedules_never_fire() {
        let (dir, mut store) = store("paused");
        let schedule = store.create("nap", Some(10), None, 0).expect("create");
        let paused = store.toggle(&schedule.id, Some(true), 5).expect("pause");
        assert!(paused.paused);
        assert_eq!(paused.next_at, None);
        assert!(store.take_due(1_000).is_empty());
        let resumed = store.toggle(&schedule.id, None, 1_000).expect("resume");
        assert!(!resumed.paused);
        assert_eq!(resumed.next_at, Some(1_010));
        assert!(store.take_due(1_005).is_empty());
        assert_eq!(store.take_due(1_010).len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 错过槽位合并 ----
    #[test]
    fn missed_occurrences_collapse_into_one_catch_up() {
        let (dir, mut store) = store("missed");
        let schedule = store.create("tick", Some(10), None, 0).expect("create");
        assert_eq!(schedule.next_at, Some(10));
        // now=35：10、20、30 三个槽位都到期，只补跑一次并记 2 次跳过。
        let fires = store.take_due(35);
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].missed, 2);
        assert_eq!(fires[0].scheduled_for, 10);
        let saved = &store.schedules()[0];
        assert_eq!(saved.last_fired, Some(35));
        assert_eq!(saved.next_at, Some(45));
        assert!(store.take_due(35).is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missed_daily_occurrences_collapse_into_one_catch_up() {
        let (dir, mut store) = store("missed-daily");
        let schedule = store
            .create("daily", None, Some("09:00".into()), 0)
            .expect("create");
        let now = schedule.next_at.expect("next") + 2 * SECS_PER_DAY + 5;
        let fires = store.take_due(now);
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].missed, 2);
        let saved = &store.schedules()[0];
        assert_eq!(saved.last_fired, Some(now));
        assert_eq!(saved.next_at, Some(32_400 + 3 * SECS_PER_DAY));
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 触发节奏 ----
    #[test]
    fn two_second_interval_fires_twice_in_five_seconds() {
        let (dir, mut store) = store("ticks");
        store.create("beat", Some(2), None, 0).expect("create");
        let mut fired_at = Vec::new();
        for now in 1..=5 {
            for _ in store.take_due(now) {
                fired_at.push(now);
            }
        }
        // 以约 100ms 的 tick 走五秒，只会命中 2s 和 4s 两个槽位。
        assert_eq!(fired_at, vec![2, 4]);
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 持久化与损坏文件 ----
    #[test]
    fn persist_round_trips_the_table() {
        let (dir, mut store) = store("persist");
        let first = store
            .create("first", Some(90), None, 1_000)
            .expect("create first");
        let second = store
            .create("second", None, Some("23:30".into()), 1_000)
            .expect("create second");
        let path = schedules_path(&dir);
        let bytes = fs::read(&path).expect("read table");
        assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]), "no BOM");
        let reloaded = ScheduleStore::load(&dir);
        assert_eq!(reloaded.schedules(), &[first.clone(), second.clone()]);
        // 暂停状态能跨重启保留。
        let paused_at = store.toggle(&first.id, Some(true), 2_000).expect("pause");
        assert_eq!(paused_at.next_at, None);
        let reloaded = ScheduleStore::load(&dir);
        assert!(reloaded.schedules()[0].paused);
        assert_eq!(reloaded.schedules()[0].next_at, None);
        // 删除同样会落盘。
        assert!(store.delete(&second.id).expect("delete"));
        assert!(!store.delete(&second.id).expect("delete again"));
        let reloaded = ScheduleStore::load(&dir);
        assert_eq!(reloaded.schedules().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_corrupt_table_reads_as_empty() {
        let dir = temp_dir("corrupt");
        fs::write(schedules_path(&dir), b"{not json").expect("write corrupt");
        let store = ScheduleStore::load(&dir);
        assert!(store.schedules().is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
