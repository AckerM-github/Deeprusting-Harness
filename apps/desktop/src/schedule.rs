//! 计划任务宿主：一张小型 JSON 表，加上驱动它的可注入定时器。
//!
//! 任务存于 `<data_dir>/schedules.json`，时间戳一律是 Unix 纪元起的 UTC 秒；这些类型同时
//! 跨 Tauri IPC 进入设置对话框，因此字段都按 camelCase 序列化。
//!
//! 定时器是唯一写入者：到点后先记录 `last_fired` 和重算的 `next_at`，再启动这一轮，避免
//! 启动期间第二次 tick 重复触发；错过的多次只合并成一次补跑，跳过数记入 `missed`。这里没有
//! 操作系统级调度，任务仅在桌面应用运行时触发，`start`/`stop` 把这一生命周期绑定到窗口。
//!
//! 为了让「到点 → 新会话 → 落盘 → 通知 UI」整条链路可测，时钟与 tick 间隔都能注入：
//! [`ScheduleHost::with_clock`] 换掉取时间的来源，[`ScheduleHost::start_with`] 换掉循环的节奏
//! 与宿主能力（[`ScheduleRuntime`]），测试里用记录器就能跑真实 ticker 而不必开窗口。

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use drust_headless::{ApprovalMode, CancelToken, HeadlessConfig, RunStatus};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::slots::{now_millis, SessionSlot, SlotKind};
use crate::state::AppState;

/// 任务表或任务「在跑」状态变化时发给 UI 的事件名。
pub const SCHEDULES_CHANGED_EVENT: &str = "schedules-changed";
/// 后台轮新建或改动了会话后发给 UI 的事件名，侧栏据此刷新会话列表。
pub const SESSIONS_CHANGED_EVENT: &str = "sessions-changed";

/// 数据目录下存放任务表的文件名。
const SCHEDULES_FILE: &str = "schedules.json";
/// 桌面端自有的触发关联日志；会话事件枚举里没有 schedule 类型。
const FIRES_FILE: &str = "schedule-fires.jsonl";
/// 定时器扫描到期条目的间隔。
const TICK: Duration = Duration::from_secs(30);
/// 触发日志超过这个大小时轮转成 `.jsonl.1`，避免常驻应用把磁盘写满。
const FIRES_MAX_BYTES: u64 = 1_048_576;
/// 一天的秒数，用于把 UTC 时间戳归到当天零点。
const SECS_PER_DAY: i64 = 86_400;
/// 允许的时区偏移下限（现实里存在的 UTC-12:00）。
const MIN_OFFSET_SECS: i32 = -12 * 3600;
/// 允许的时区偏移上限（现实里存在的 UTC+14:00）。
const MAX_OFFSET_SECS: i32 = 14 * 3600;
/// 后台轮在触发日志与事件里的来源标记。
const SOURCE_SCHEDULE: &str = "schedule";
/// 后台轮的审批模式标记：无人值守，一律放行（见 [`background_config`]）。
const APPROVAL_ALLOW: &str = "allow";
/// 进程内自增序号，保证同一秒内新建的任务 id 也不重复。
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// 可注入的时钟：返回当前 UTC 秒。任务表与定时器只在需要「现在」时通过它取时间。
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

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

/// 触发日志轮转后的备份路径。
fn fires_backup_path(path: &Path) -> PathBuf {
    path.with_extension("jsonl.1")
}

// serde 的 skip_serializing_if：`running` 只在真的在跑时出现。
fn is_false(value: &bool) -> bool {
    !*value
}

/// 一条计划任务。
///
/// `every_secs`（固定间隔）与 `at`（每日的墙上时刻）恰好设置一个。`next_at` 存在时是
/// 权威值：`None` 表示任务已暂停或尚未计算。
///
/// `at` 默认按 UTC 解释；给了 `utc_offset_secs` 时按「该偏移下的本地墙上时间」解释，
/// 例如 +08:00 的 `09:00` 对应 UTC `01:00`。偏移在创建/编辑时由 UI 按浏览器时区填入，
/// 因此跨夏令时切换后需要重新编辑一次。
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
    /// 每日触发时刻（规范化的 `HH:MM`）；与 `every_secs` 互斥。
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// `at` 所依据的本地时区偏移（秒，东为正）；缺省表示 `at` 是 UTC。
    pub utc_offset_secs: Option<i32>,
    #[serde(default)]
    /// 是否暂停；暂停时不计算 `next_at`，也不会触发。
    pub paused: bool,
    #[serde(default)]
    /// 最近一次真实触发时间（UTC 秒），仅用于展示。
    pub last_fired: Option<i64>,
    #[serde(default)]
    /// 下一次应触发时间（UTC 秒）；`None` 表示暂停或尚未计算。
    pub next_at: Option<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    /// 这一轮是否正在后台跑。只是列表的展示装饰：任务表里恒为 false，永不落盘。
    pub running: bool,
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
        // `at` 是本地墙上时间：先把它所在本地日的零点换算成 UTC 时刻，再加时刻偏移。
        // 偏移为 0（或没有偏移）时退化成原来的 UTC 公式。
        let offset = i64::from(self.utc_offset_secs.unwrap_or(0));
        let day_start = base.saturating_sub((base.saturating_add(offset)).rem_euclid(SECS_PER_DAY));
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
    ///
    /// 只测试使用：生产路径统一走带注入时钟的 [`ScheduleStore::load_at`]，
    /// 免得系统时钟在启动瞬间被读两次。
    #[cfg(test)]
    pub fn load(data_dir: &Path) -> Self {
        Self::load_at(data_dir, now_secs())
    }

    // 与 `load` 相同，但用注入的 `now` 补算 `next_at`；生产启动也走这里，时钟只取一次。
    fn load_at(data_dir: &Path, now: i64) -> Self {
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
        for schedule in &mut schedules {
            // `running` 只活在内存里；从磁盘读到的表一律当作没在跑。
            schedule.running = false;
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
        utc_offset_secs: Option<i32>,
        now: i64,
    ) -> Result<Schedule, String> {
        let (prompt, every_secs, at, utc_offset_secs) =
            checked_cadence(prompt, every_secs, at, utc_offset_secs)?;
        let mut schedule = Schedule {
            id: new_id(now),
            prompt,
            every_secs,
            at,
            utc_offset_secs,
            paused: false,
            last_fired: None,
            next_at: None,
            running: false,
        };
        schedule.next_at = schedule.next_after(now);
        self.schedules.push(schedule.clone());
        self.persist()?;
        Ok(schedule)
    }

    /// 就地修改一条任务的提示词与触发节奏（`paused` 保持不变），并按 `now` 重算下次触发。
    ///
    /// 校验与 [`ScheduleStore::create`] 完全一致：改坏了不会写入，任务表保持原样。
    pub fn update(
        &mut self,
        id: &str,
        prompt: &str,
        every_secs: Option<u64>,
        at: Option<String>,
        utc_offset_secs: Option<i32>,
        now: i64,
    ) -> Result<Schedule, String> {
        let (prompt, every_secs, at, utc_offset_secs) =
            checked_cadence(prompt, every_secs, at, utc_offset_secs)?;
        let schedule = self
            .schedules
            .iter_mut()
            .find(|schedule| schedule.id == id)
            .ok_or_else(|| "unknown schedule".to_string())?;
        schedule.prompt = prompt;
        schedule.every_secs = every_secs;
        schedule.at = at;
        schedule.utc_offset_secs = utc_offset_secs;
        // 改的是「节奏」，不是历史：`last_fired` 保留供展示，下次触发一律从 now 往后算，
        // 免得把过去很久的槽位当成刚到期而在下一个 tick 立刻补跑。
        schedule.next_at = schedule.next_after(now);
        let saved = schedule.clone();
        self.persist()?;
        Ok(saved)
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
    /// 在调用方 spawn 任何一轮之前先持久化，因此标记与触发之间崩溃也不会重复跑同一个槽位
    /// （代价是可能漏掉这一次，见 ARCHITECTURE §2.30）。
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

/// 校验并规范化之后的任务节奏：提示词、间隔、每日时刻、时区偏移。
///
/// 单独起名只是为了让 `create`/`update` 的返回类型可读，clippy 也不再把四元组当复杂类型。
type Cadence = (String, Option<u64>, Option<String>, Option<i32>);

// `create` 与 `update` 共用同一套校验：提示词非空、间隔与每日时刻恰好一个、间隔至少一秒、
// 每日时刻规范化成 `HH:MM`；时区偏移只跟着每日时刻走，并限制在现实存在的范围内。
fn checked_cadence(
    prompt: &str,
    every_secs: Option<u64>,
    at: Option<String>,
    utc_offset_secs: Option<i32>,
) -> Result<Cadence, String> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err("a schedule needs a prompt".to_string());
    }
    match (every_secs, at) {
        (Some(_), Some(_)) => Err("a schedule is either an interval or a time of day".to_string()),
        (None, None) => Err("a schedule needs an interval or a time of day".to_string()),
        (Some(every), None) => {
            if every == 0 {
                return Err("an interval must be at least one second".to_string());
            }
            Ok((prompt.to_string(), Some(every), None, None))
        }
        (None, Some(at)) => {
            let offset = match utc_offset_secs {
                None => None,
                Some(offset) if (MIN_OFFSET_SECS..=MAX_OFFSET_SECS).contains(&offset) => {
                    Some(offset)
                }
                Some(_) => return Err("a time zone offset is out of range".to_string()),
            };
            Ok((prompt.to_string(), None, Some(normalize_at(&at)?), offset))
        }
    }
}

/// 任务表或在跑状态的变化，随 [`SCHEDULES_CHANGED_EVENT`] 发给 UI。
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
    fn started(schedule: &str) -> Self {
        Self {
            phase: "started",
            schedule: schedule.to_string(),
            session: None,
            error: None,
            source: SOURCE_SCHEDULE,
        }
    }

    fn finished(record: &FireRecord) -> Self {
        Self {
            phase: "finished",
            schedule: record.schedule.clone(),
            session: (!record.session.is_empty()).then(|| record.session.clone()),
            error: record.error.clone(),
            source: SOURCE_SCHEDULE,
        }
    }
}

/// 后台轮需要的宿主能力：取配置与数据目录、把变化通知 UI。
///
/// 生产实现由 Tauri 的 [`AppHandle`] 提供（[`TauriRuntime`]）；测试里换成记录器，就能在
/// 不开窗口的情况下用真实 ticker 跑完整链路（到点 → 新会话 → 触发日志 → 事件）。
pub trait ScheduleRuntime: Send + Sync + 'static {
    /// 这一轮要用的配置；`None` 表示当前没有可用配置，这一轮以错误收尾。
    fn config(&self) -> Option<HeadlessConfig>;
    /// 触发日志与数据目录的根。
    fn data_dir(&self) -> PathBuf;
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

/// 生产端的后台轮宿主：从 [`AppState`] 取配置与数据目录，向窗口发事件。
struct TauriRuntime {
    app: AppHandle,
}

impl ScheduleRuntime for TauriRuntime {
    fn config(&self) -> Option<HeadlessConfig> {
        self.app.state::<AppState>().config()
    }

    fn data_dir(&self) -> PathBuf {
        self.app.state::<AppState>().data_dir().clone()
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

/// 进程内唯一的任务表、定时器与在跑任务的所有权。
pub struct ScheduleHost {
    core: Arc<ScheduleCore>,
    shutdown: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
}

/// 定时器与在跑任务共享的核心状态；用 Arc 复制进 spawn 出来的任务。
struct ScheduleCore {
    store: Mutex<ScheduleStore>,
    clock: Clock,
    /// 正在跑的任务：id → 这一轮的取消句柄。既是「在跑」标记，也是取消入口。
    running: Mutex<HashMap<String, CancelToken>>,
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
        let now = clock();
        Self {
            core: Arc::new(ScheduleCore {
                store: Mutex::new(ScheduleStore::load_at(data_dir, now)),
                clock,
                running: Mutex::new(HashMap::new()),
            }),
            shutdown: Mutex::new(None),
        }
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
    /// `false` 表示没有在跑的轮（或句柄还没绑定到 loop），不是错误。
    pub fn cancel(&self, id: &str) -> bool {
        let token = self
            .core
            .running
            .lock()
            .ok()
            .and_then(|running| running.get(id).cloned());
        token.is_some_and(|token| token.cancel())
    }

    /// 把所有到期任务标记为已触发并返回。
    ///
    /// 只测试使用：生产定时器在 `start_with` 的 spawn 里直接驱动 `core`，
    /// 这里留一个同步入口好让验收测试按注入时钟推进而不真的等 30s。
    #[cfg(test)]
    pub fn tick(&self, now: i64) -> Vec<DueFire> {
        self.core.tick(now)
    }

    /// 启动一条到期任务的后台轮；见 [`ScheduleCore::dispatch`]。只测试使用。
    #[cfg(test)]
    pub fn dispatch(&self, runtime: Arc<dyn ScheduleRuntime>, fire: DueFire) -> bool {
        self.core.dispatch(runtime, fire)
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
        let core = Arc::clone(&self.core);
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
                        let now = (core.clock)();
                        for fire in core.tick(now) {
                            eprintln!(
                                "[drust-desktop] schedule {} is due (missed {})",
                                fire.schedule.id, fire.missed
                            );
                            core.dispatch(Arc::clone(&runtime), fire);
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

    // 锁中毒统一映射为空错误，由调用方转成「任务表不可用」，不把 PoisonError 漏给 IPC。
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, ScheduleStore>, ()> {
        self.core.store.lock().map_err(|_| ())
    }
}

impl ScheduleCore {
    // 取到期任务；任务表不可用时按没有到期任务处理，定时器继续转。
    fn tick(&self, now: i64) -> Vec<DueFire> {
        self.store
            .lock()
            .map(|mut store| store.take_due(now))
            .unwrap_or_default()
    }

    // 把一条到期任务交给后台轮：先在 `running` 表里登记（这既是 UI 的「在跑」标记，
    // 也是取消入口），再 spawn；同一任务上一轮没跑完时直接跳过，避免叠出第二个 turn。
    //
    // 返回值表示是否真的启动了这一轮，便于测试断言与日志对账。
    fn dispatch(self: &Arc<Self>, runtime: Arc<dyn ScheduleRuntime>, fire: DueFire) -> bool {
        let cancel = CancelToken::new();
        {
            let Ok(mut running) = self.running.lock() else {
                eprintln!("[drust-desktop] the running table is unavailable");
                return false;
            };
            if running.contains_key(&fire.schedule.id) {
                eprintln!(
                    "[drust-desktop] schedule {} is still running; skipping this slot",
                    fire.schedule.id
                );
                return false;
            }
            running.insert(fire.schedule.id.clone(), cancel.clone());
        }
        runtime.schedules_changed(&SchedulesChanged::started(&fire.schedule.id));
        let core = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let record = fire_turn(runtime.as_ref(), &fire, cancel).await;
            append_fire(&runtime.data_dir(), &record);
            if let Ok(mut running) = core.running.lock() {
                running.remove(&fire.schedule.id);
            }
            runtime.schedules_changed(&SchedulesChanged::finished(&record));
            // 只有真的建了会话才需要刷新侧栏；出错的那一轮没有新会话。
            if !record.session.is_empty() {
                runtime.sessions_changed();
            }
        });
        true
    }
}

/// 跑一次计划好的对话轮次；ticker 不会等待模型调用，因此不会被卡住。
async fn fire_turn(
    runtime: &dyn ScheduleRuntime,
    fire: &DueFire,
    cancel: CancelToken,
) -> FireRecord {
    let schedule = &fire.schedule;
    // 先占会话槽：到并发上限时不排队，直接记失败留痕（触发记录里能看到原因）。
    let slot = match runtime.begin_background(&schedule.id) {
        Ok(slot) => slot,
        Err(err) => {
            eprintln!("[drust-desktop] schedule {} skipped: {err}", schedule.id);
            return FireRecord::failed(schedule, fire, err);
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
        return FireRecord::failed(schedule, fire, "no configuration".to_string());
    };
    let config = background_config(config);
    let prompt = schedule.prompt.clone();
    let record = match drust_headless::run_scheduled_turn_with_cancel(
        &config,
        &prompt,
        &schedule.id,
        fire.scheduled_for,
        fire.missed,
        cancel,
    )
    .await
    {
        Ok(outcome) => FireRecord::finished(&outcome, schedule, fire),
        Err(err) => FireRecord::failed(schedule, fire, err.to_string()),
    };
    // 成功才有真实会话 id：把草稿键迁过去，否则按原键释放。
    let session = if record.session.is_empty() {
        None
    } else {
        Some(record.session.as_str())
    };
    runtime.end_background(&slot, session);
    record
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
    /// 这一轮由谁发起；后台轮固定 `schedule`，与交互轮区分。
    source: &'static str,
    /// 后台轮的审批模式；无人值守，固定 `allow`。
    approval: &'static str,
    /// 这一轮是否是被要求取消后收尾的。
    canceled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl FireRecord {
    // 正常收尾：会话 id 与运行状态一并记下，供 UI 与对账使用。
    fn finished(
        outcome: &drust_headless::TurnOutcome,
        schedule: &Schedule,
        fire: &DueFire,
    ) -> Self {
        Self {
            kind: "schedule.fired",
            schedule: schedule.id.clone(),
            session: outcome.session_id.clone(),
            scheduled_for: fire.scheduled_for,
            missed: fire.missed,
            fired_at: now_secs(),
            source: SOURCE_SCHEDULE,
            approval: APPROVAL_ALLOW,
            canceled: outcome.status == RunStatus::Cancelled,
            error: None,
        }
    }

    // 没能跑起来的一轮：会话为空，错误原因写进日志，UI 收到 finished 事件但不会刷新侧栏。
    fn failed(schedule: &Schedule, fire: &DueFire, error: String) -> Self {
        Self {
            kind: "schedule.fired",
            schedule: schedule.id.clone(),
            session: String::new(),
            scheduled_for: fire.scheduled_for,
            missed: fire.missed,
            fired_at: now_secs(),
            source: SOURCE_SCHEDULE,
            approval: APPROVAL_ALLOW,
            canceled: false,
            error: Some(error),
        }
    }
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
    rotate_fires(&path);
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

// 触发日志超过上限时挪成 `<name>.1`（只保留一代）；轮转失败只记日志，不拦下这一轮。
fn rotate_fires(path: &Path) {
    let Ok(metadata) = fs::metadata(path) else {
        return;
    };
    if metadata.len() < FIRES_MAX_BYTES {
        return;
    }
    let backup = fires_backup_path(path);
    let _ = fs::remove_file(&backup);
    if let Err(err) = fs::rename(path, &backup) {
        eprintln!("[drust-desktop] cannot rotate {}: {err}", path.display());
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
    //! 计划表与定时循环的测试：计算、校验、暂停、错过合并、持久化、损坏文件，以及用注入
    //! 时钟 + 真实 ticker + 本地假 server 跑通「到点 → 新会话 → 落盘 → 事件」整条链路。
    //!
    //! 不变量：不访问外网（假 server 监听 127.0.0.1）、每个用例独立临时目录、不依赖
    //! 系统时钟与世界时区设置。
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, AtomicI64};
    use std::sync::Condvar;

    use drust_agent::BudgetLimits;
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

    fn store(tag: &str) -> (PathBuf, ScheduleStore) {
        let dir = temp_dir(tag);
        let store = ScheduleStore::load(&dir);
        (dir, store)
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

    // ---- next_at 计算 ----
    #[test]
    fn next_at_for_an_interval_counts_from_now() {
        let (dir, mut store) = store("interval");
        let schedule = store
            .create("ping", Some(60), None, None, 1_000)
            .expect("create");
        assert_eq!(schedule.next_at, Some(1_060));
        assert_eq!(schedule.every_secs, Some(60));
        assert_eq!(schedule.at, None);
        assert_eq!(schedule.utc_offset_secs, None);
        assert!(!schedule.paused);
        assert!(!schedule.running);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn next_at_for_a_daily_time_rolls_to_tomorrow() {
        let (dir, mut store) = store("daily");
        // 基准 00:00 UTC → 当天 09:00。
        let schedule = store
            .create("standup", None, Some("09:00".to_string()), None, 0)
            .expect("create");
        assert_eq!(schedule.next_at, Some(32_400));
        // 基准 10:00 UTC → 下一个匹配槽位已是明天。
        let later = store
            .create("later", None, Some("9:5".to_string()), None, 36_000)
            .expect("create");
        assert_eq!(later.at.as_deref(), Some("09:05"));
        // 09:05 是当天第 32_700 秒，基准 10:00 已越过它。
        assert_eq!(later.next_at, Some(32_700 + SECS_PER_DAY));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_local_time_of_day_is_converted_with_the_recorded_offset() {
        let (dir, mut store) = store("local-time");
        // UTC 00:00 时 +08:00 的当地时间是 08:00，所以当地 09:00 对应 UTC 01:00。
        let schedule = store
            .create("standup", None, Some("09:00".into()), Some(8 * 3600), 0)
            .expect("create");
        assert_eq!(schedule.next_at, Some(3_600));
        assert_eq!(schedule.utc_offset_secs, Some(28_800));
        // 偏移随任务落盘，重启后仍按本地时间换算。
        let reloaded = ScheduleStore::load(&dir);
        assert_eq!(reloaded.schedules()[0].utc_offset_secs, Some(28_800));
        // 不带偏移时同一墙上时间按 UTC 解释。
        let utc = store
            .create("utc", None, Some("09:00".into()), None, 0)
            .expect("create");
        assert_eq!(utc.next_at, Some(32_400));
        // 负偏移（UTC-05:00）同样换算：当地 09:00 是 UTC 14:00。
        let west = store
            .create("west", None, Some("09:00".into()), Some(-5 * 3600), 0)
            .expect("create");
        assert_eq!(west.next_at, Some(50_400));
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 参数校验 ----
    #[test]
    fn invalid_schedules_are_rejected() {
        let (dir, mut store) = store("invalid");
        assert!(store.create("   ", Some(60), None, None, 0).is_err());
        assert!(store
            .create("both", Some(60), Some("09:00".into()), None, 0)
            .is_err());
        assert!(store.create("neither", None, None, None, 0).is_err());
        assert!(store.create("zero", Some(0), None, None, 0).is_err());
        assert!(store
            .create("bad time", None, Some("09:75".into()), None, 0)
            .is_err());
        // 时区偏移只在有每日时刻时才有意义，且必须落在现实存在的范围内。
        assert!(store
            .create("bad offset", None, Some("09:00".into()), Some(15 * 3600), 0)
            .is_err());
        assert!(store
            .create(
                "bad offset west",
                None,
                Some("09:00".into()),
                Some(-13 * 3600),
                0
            )
            .is_err());
        assert!(store.schedules().is_empty());
        // 间隔型任务忽略偏移字段：它不参与计算，也不该被当成错误。
        let interval = store
            .create("interval with tz", Some(60), None, Some(3600), 0)
            .expect("create");
        assert_eq!(interval.utc_offset_secs, None);
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 编辑 ----
    #[test]
    fn update_replaces_the_cadence_and_recomputes_next_at() {
        let (dir, mut store) = store("update");
        let created = store
            .create("old", Some(60), None, None, 0)
            .expect("create");
        assert_eq!(created.next_at, Some(60));
        let updated = store
            .update(&created.id, "new prompt", Some(10), None, None, 1_000)
            .expect("update");
        assert_eq!(updated.prompt, "new prompt");
        assert_eq!(updated.every_secs, Some(10));
        assert_eq!(updated.next_at, Some(1_010));
        assert_eq!(store.schedules().len(), 1, "update 不新增任务");
        // 校验失败或未知 id 都不改动任务表。
        assert!(store
            .update(&created.id, "bad", Some(0), None, None, 2_000)
            .is_err());
        assert!(store
            .update(&created.id, "  ", Some(5), None, None, 2_000)
            .is_err());
        assert!(store
            .update("sch-missing", "x", Some(5), None, None, 2_000)
            .is_err());
        assert_eq!(store.schedules()[0].prompt, "new prompt");
        assert_eq!(store.schedules()[0].next_at, Some(1_010));
        // 改到每日时刻时按新的本地偏移重算。
        let daily = store
            .update(
                &created.id,
                "daily",
                None,
                Some("09:00".into()),
                Some(8 * 3600),
                0,
            )
            .expect("update");
        assert_eq!(daily.at.as_deref(), Some("09:00"));
        assert_eq!(daily.utc_offset_secs, Some(28_800));
        assert_eq!(daily.next_at, Some(3_600));
        // 改到已过去的槽位不会在下一个 tick 立刻补跑：下次触发从 now 往后算。
        let daytime = store
            .update(
                &created.id,
                "daytime",
                None,
                Some("09:00".into()),
                None,
                100,
            )
            .expect("update");
        assert_eq!(daytime.next_at, Some(32_400));
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 暂停与恢复 ----
    #[test]
    fn paused_schedules_never_fire() {
        let (dir, mut store) = store("paused");
        let schedule = store
            .create("nap", Some(10), None, None, 0)
            .expect("create");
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
        let schedule = store
            .create("tick", Some(10), None, None, 0)
            .expect("create");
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
            .create("daily", None, Some("09:00".into()), None, 0)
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

    // ---- 触发节奏（槽位层）----
    #[test]
    fn two_second_interval_fires_twice_in_five_seconds() {
        let (dir, mut store) = store("ticks");
        store
            .create("beat", Some(2), None, None, 0)
            .expect("create");
        let mut fired_at = Vec::new();
        for now in 1..=5 {
            for _ in store.take_due(now) {
                fired_at.push(now);
            }
        }
        // 以 1s 的 tick 走五秒，只会命中 2s 和 4s 两个槽位。
        assert_eq!(fired_at, vec![2, 4]);
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 持久化与损坏文件 ----
    #[test]
    fn persist_round_trips_the_table() {
        let (dir, mut store) = store("persist");
        let first = store
            .create("first", Some(90), None, None, 1_000)
            .expect("create first");
        let second = store
            .create("second", None, Some("23:30".into()), None, 1_000)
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
        data_dir: PathBuf,
        gate: Mutex<bool>,
        released: Condvar,
        changes: Mutex<Vec<SchedulesChanged>>,
        sessions: AtomicU64,
    }

    impl GatedRuntime {
        fn new(data_dir: &Path) -> Self {
            Self {
                data_dir: data_dir.to_path_buf(),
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

        fn data_dir(&self) -> PathBuf {
            self.data_dir.clone()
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
        let runtime = Arc::new(GatedRuntime::new(&dir));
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
        let token = CancelToken::new();
        let flag = Arc::new(AtomicBool::new(false));
        token.bind(flag.clone());
        host.core
            .running
            .lock()
            .expect("running")
            .insert(schedule.id.clone(), token);
        assert!(host.cancel(&schedule.id));
        assert!(flag.load(Ordering::SeqCst), "取消标志被置位");
        assert!(!host.cancel("sch-missing"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn list_marks_running_schedules_and_never_persists_the_flag() {
        let dir = temp_dir("list-running");
        let host = ScheduleHost::with_clock(&dir, fixed_clock(0));
        let schedule = host.create("beat", Some(60), None, None).expect("create");
        assert!(!host.list()[0].running);
        host.core
            .running
            .lock()
            .expect("running")
            .insert(schedule.id.clone(), CancelToken::new());
        let listed = host.list().into_iter().next().expect("listed");
        assert!(listed.running);
        let json = serde_json::to_value(&listed).expect("json");
        assert_eq!(json["running"], serde_json::json!(true));
        // `running` 只是列表装饰：它不进 schedules.json。
        let text = fs::read_to_string(schedules_path(&dir)).expect("table");
        assert!(!text.contains("running"), "running must not be persisted");
        let _ = fs::remove_dir_all(dir);
    }

    // ---- 触发日志轮转 ----
    #[test]
    fn the_fire_log_rotates_when_it_grows_too_large() {
        let dir = temp_dir("rotation");
        let path = fires_path(&dir);
        let big = vec![b'{'; (FIRES_MAX_BYTES + 1) as usize];
        fs::write(&path, &big).expect("seed log");
        let schedule = Schedule {
            id: "sch-rot".to_string(),
            prompt: "x".to_string(),
            every_secs: Some(60),
            at: None,
            utc_offset_secs: None,
            paused: false,
            last_fired: None,
            next_at: None,
            running: false,
        };
        let fire = DueFire {
            schedule: schedule.clone(),
            scheduled_for: 60,
            missed: 0,
        };
        append_fire(
            &dir,
            &FireRecord::failed(&schedule, &fire, "boom".to_string()),
        );
        let backup = fires_backup_path(&path);
        assert!(backup.exists(), "oversized log rotated");
        assert_eq!(
            fs::metadata(&backup).expect("backup meta").len(),
            FIRES_MAX_BYTES + 1
        );
        let lines = read_lines(&path);
        assert_eq!(lines.len(), 1, "rotated log holds exactly the new line");
        let record: serde_json::Value = serde_json::from_str(&lines[0]).expect("fire json");
        assert_eq!(record["type"], serde_json::json!("schedule.fired"));
        assert_eq!(record["error"], serde_json::json!("boom"));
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
        data_dir: PathBuf,
        changes: Mutex<Vec<SchedulesChanged>>,
        sessions: AtomicU64,
    }

    impl RecordingRuntime {
        fn new(config: HeadlessConfig, data_dir: &Path) -> Self {
            Self {
                config: Some(config),
                data_dir: data_dir.to_path_buf(),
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

        fn data_dir(&self) -> PathBuf {
            self.data_dir.clone()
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
        let runtime = Arc::new(RecordingRuntime::new(
            test_config(&dir, &server.base_url),
            &dir,
        ));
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
