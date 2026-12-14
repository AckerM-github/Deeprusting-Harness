//! 触发审计：`schedule-fires.jsonl` 的每条记录与追加/轮转逻辑。
//!
//! 审计日志只用于对账，不是事实来源；写失败只打 stderr，不影响已经跑完的那一轮。
//! 会话内的 `schedule.fired` 事件仍由宿主执行器（桌面经 headless）写进会话日志，
//! 这里不碰会话文件。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::store::{now_secs, DueFire, Schedule};

/// 数据目录下触发审计日志的文件名。
const FIRES_FILE: &str = "schedule-fires.jsonl";
/// 触发日志超过这个大小时轮转成 `.jsonl.1`，避免常驻应用把磁盘写满。
pub const FIRES_MAX_BYTES: u64 = 1_048_576;
/// 后台轮在触发日志与事件里的来源标记。
pub const SOURCE_SCHEDULE: &str = "schedule";
/// 后台轮的审批模式标记：无人值守，一律放行。
pub const APPROVAL_ALLOW: &str = "allow";

/// 数据目录里触发日志的路径。
pub fn fires_path(data_dir: &Path) -> PathBuf {
    data_dir.join(FIRES_FILE)
}

/// 触发日志轮转后的备份路径。
fn fires_backup_path(path: &Path) -> PathBuf {
    path.with_extension("jsonl.1")
}

/// 宿主侧一轮触发的执行结果；与具体的 turn 结果类型解耦，由宿主适配层构造。
#[derive(Debug, Clone)]
pub struct FireOutcome {
    /// 本轮新建或续写的会话 id；没跑起来时为空串。
    pub session: String,
    /// 这一轮是否在被请求取消后收尾。
    pub canceled: bool,
    /// 失败原因；成功收尾时为 `None`。
    pub error: Option<String>,
}

impl FireOutcome {
    /// 成功收尾（含被取消后收尾）；`session` 是真实会话 id。
    pub fn finished(session: impl Into<String>, canceled: bool) -> Self {
        Self {
            session: session.into(),
            canceled,
            error: None,
        }
    }

    /// 没能跑起来的一轮：没有会话，原因原样记进审计日志。
    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            session: String::new(),
            canceled: false,
            error: Some(error.into()),
        }
    }

    /// 把宿主结果变成一条触发审计记录；有 `error` 即按失败记录。
    pub fn into_record(self, schedule: &Schedule, fire: &DueFire) -> FireRecord {
        match self.error {
            Some(error) => FireRecord::failed(schedule, fire, error),
            None => FireRecord::finished(self.session, self.canceled, schedule, fire),
        }
    }
}

/// 触发关联日志的一行。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FireRecord {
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
    fn finished(session: String, canceled: bool, schedule: &Schedule, fire: &DueFire) -> Self {
        Self {
            kind: "schedule.fired",
            schedule: schedule.id.clone(),
            session,
            scheduled_for: fire.scheduled_for,
            missed: fire.missed,
            fired_at: now_secs(),
            source: SOURCE_SCHEDULE,
            approval: APPROVAL_ALLOW,
            canceled,
            error: None,
        }
    }

    /// 没能跑起来的一轮：会话为空，错误原因写进日志，UI 收到 finished 事件但不会刷新侧栏。
    pub fn failed(schedule: &Schedule, fire: &DueFire, error: String) -> Self {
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

    /// 本轮对应的任务 id。
    pub fn schedule_id(&self) -> &str {
        &self.schedule
    }

    /// 本轮新建的会话 id；失败时为空串。
    pub fn session(&self) -> &str {
        &self.session
    }

    /// 失败原因；成功收尾时为 `None`。
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

/// 追加一行 JSONL 触发记录；日志写失败只打到 stderr，不影响已经跑完的那一轮。
pub fn append_fire(data_dir: &Path, record: &FireRecord) {
    if let Err(err) = fs::create_dir_all(data_dir) {
        eprintln!(
            "[drust-schedule] cannot create the data directory {}: {err}",
            data_dir.display()
        );
        return;
    }
    let path = fires_path(data_dir);
    rotate_fires(&path);
    let mut file = match fs::OpenOptions::new().create(true).append(true).open(&path) {
        Ok(file) => file,
        Err(err) => {
            eprintln!("[drust-schedule] cannot open {}: {err}", path.display());
            return;
        }
    };
    match serde_json::to_string(record) {
        Ok(line) => {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
        Err(err) => eprintln!("[drust-schedule] cannot encode a schedule fire: {err}"),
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
        eprintln!("[drust-schedule] cannot rotate {}: {err}", path.display());
    }
}
