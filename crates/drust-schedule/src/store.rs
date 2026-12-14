//! 计划任务的规则与持久化：任务类型、节奏校验、下次触发计算、到期判定与任务表文件。
//!
//! 这里不读时钟、不启动任何定时器：需要「现在」的入口都由调用方传入（[`Clock`] 或
//! `now` 参数），因此同一份任务表在任何时刻的结论都是确定的。
//! 任务存于 `<data_dir>/schedules.json`（原子写、无 BOM、坏文件按空表）；时间戳一律是
//! Unix 纪元起的 UTC 秒，字段按 camelCase 序列化以跨 Tauri IPC 进设置界面。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// 数据目录下存放任务表的文件名。
const SCHEDULES_FILE: &str = "schedules.json";
/// 一天的秒数，用于把 UTC 时间戳归到当天零点。
const SECS_PER_DAY: i64 = 86_400;
/// 允许的时区偏移下限（现实里存在的 UTC-12:00）。
const MIN_OFFSET_SECS: i32 = -12 * 3600;
/// 允许的时区偏移上限（现实里存在的 UTC+14:00）。
const MAX_OFFSET_SECS: i32 = 14 * 3600;
/// 进程内自增序号，保证同一秒内新建的任务 id 也不重复。
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// 可注入的时钟：返回当前 UTC 秒。任务表与调度服务只在需要「现在」时通过它取时间。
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

    // 判断 `now` 时是否到期，并算出从 `next_at` 到 `now` 跳过了几个槽位。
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

/// 一条到期待触发的任务快照，连同它对应的槽位，供宿主启动这一轮。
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
    /// 为 `data_dir` 载入任务表，并用注入的 `now` 补算缺失的下次触发时间。
    ///
    /// 读不到或解析不了只打日志并退回空表：一次性的文件问题不应让设置窗口打不开。
    pub fn load_at(data_dir: &Path, now: i64) -> Self {
        let path = schedules_path(data_dir);
        let mut schedules: Vec<Schedule> = match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(table) => table,
                Err(err) => {
                    eprintln!("[drust-schedule] cannot read {}: {err}", path.display());
                    Vec::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => {
                eprintln!("[drust-schedule] cannot read {}: {err}", path.display());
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
        // 先记下旧表：落盘失败时回滚，绝不把“未持久化”的到期槽位拿去触发。
        let before = self.schedules.clone();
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
                eprintln!("[drust-schedule] cannot persist schedules: {err}");
                self.schedules = before;
                return Vec::new();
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
