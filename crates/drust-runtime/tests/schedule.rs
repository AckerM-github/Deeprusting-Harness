//! runtime-schedule 行的契约测试：装配提供 `ScheduleService`、删行降级、schema 可发现、
//! 行配置拒绝未知字段、固定时钟注入、持久化与到期触发编排。
//!
//! 全部离线：不启动窗口、不连接网络；到点由注入时钟推进。

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use drust_kernel::Bundle;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest};
use drust_runtime::drust_schedule::{
    fires_path, schedules_path, CancelSlot, Clock, DueFire, FireOutcome, Schedule, ScheduleDriver,
    ScheduleService, SchedulesChanged,
};
use drust_runtime::{Runtime, RuntimeConfig, ToolsService, SCHEDULE_PLUGIN_ID};

/// 不需要真实网络的假 provider：任何请求都直接失败。
struct FakeProvider;

#[async_trait]
impl LlmProvider for FakeProvider {
    fn name(&self) -> &str {
        "fake"
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        _tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        Err(LlmError::Protocol("fake provider".to_string()))
    }
}

fn base_config(dir: &Path) -> RuntimeConfig {
    RuntimeConfig::new(dir).with_provider(Arc::new(FakeProvider))
}

/// 内置 standard 能力层（不含任何用户层）。
fn standard_layers(dir: &Path) -> Vec<Bundle> {
    drust_presets::layers(Some(dir), "standard").expect("built-in standard layers")
}

/// 把标准层折成一份 bundle，方便删行。
fn standard_merged(dir: &Path) -> Bundle {
    Bundle::merged(&standard_layers(dir)).expect("standard layers compose")
}

fn without_row(bundle: Bundle, id: &str) -> Bundle {
    Bundle {
        plugins: bundle
            .plugins
            .into_iter()
            .filter(|row| row.id != id)
            .collect(),
    }
}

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

// 装配标准能力层后 `Runtime.schedule` 存在，服务把任务表写到运行时的 data_dir；
// 行 schema 可被插件页发现，并拒绝未知字段。
#[tokio::test]
async fn the_schedule_row_provides_the_schedule_service() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::assemble_with(&base_config(dir.path()), &standard_layers(dir.path()))
        .await
        .expect("standard layers assemble");

    let service = runtime
        .service::<ScheduleService>()
        .expect("runtime-schedule provides ScheduleService");
    let schedule = service
        .create("ping", Some(60), None, None)
        .expect("create schedule");
    let path = schedules_path(dir.path());
    assert!(path.exists(), "任务表落在运行时的 data_dir");
    let text = std::fs::read_to_string(&path).expect("read table");
    assert!(text.contains(&schedule.id), "任务落盘: {text}");

    let schemas = runtime.plugin_schemas();
    let (_, schema) = schemas
        .iter()
        .find(|(id, _)| *id == SCHEDULE_PLUGIN_ID)
        .expect("runtime-schedule schema is listed");
    let schema = schema.as_ref().expect("runtime-schedule row has a schema");
    assert_eq!(schema["additionalProperties"], serde_json::json!(false));
}

// 宿主可以注入进程级调度服务（固定时钟/共享任务表）：行直接提供同一实例。
#[tokio::test]
async fn an_injected_schedule_service_is_the_one_the_row_provides() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.schedule_service = Some(ScheduleService::with_clock(dir.path(), fixed_clock(0)));

    let runtime = Runtime::assemble_with(&config, &standard_layers(dir.path()))
        .await
        .expect("standard layers assemble");

    let service = runtime
        .service::<ScheduleService>()
        .expect("runtime-schedule provides the injected service");
    let schedule = service
        .create("beat", Some(10), None, None)
        .expect("create schedule");
    assert_eq!(schedule.next_at, Some(10), "使用注入时钟");
    // 注入实例与装配配置共享同一张任务表：再解析文件能看到它。
    let reloaded = ScheduleService::with_clock(dir.path(), fixed_clock(0));
    assert_eq!(reloaded.list()[0].id, schedule.id);
}

// 删掉 runtime-schedule 行：装配照常成功，但没有调度服务（降级明确，不是空实现）。
#[tokio::test]
async fn removing_the_schedule_row_disables_scheduling_without_failing() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = without_row(standard_merged(dir.path()), SCHEDULE_PLUGIN_ID);

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &[bundle])
        .await
        .expect("without runtime-schedule still assembles");

    assert!(
        runtime.service::<ScheduleService>().is_none(),
        "删行后没有 ScheduleService，宿主据此不提供调度能力"
    );
    // 其余能力照常装配：agent 与工具表都在。
    assert!(!runtime
        .service::<ToolsService>()
        .expect("ToolsService")
        .registry()
        .names()
        .is_empty());
    let schemas = runtime.plugin_schemas();
    assert!(
        schemas.iter().all(|(id, _)| *id != SCHEDULE_PLUGIN_ID),
        "删行后插件清单里也没有 runtime-schedule"
    );
}

// 行配置拼错字段会被拒绝（deny_unknown_fields），不会静默忽略。
#[tokio::test]
async fn the_schedule_row_rejects_unknown_config_fields() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-schedule"
plugin = "runtime-schedule"
kind = "runtime"

[plugins.config]
every = 5
"#,
        )
        .expect("schedule patch layer parses"),
    );

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect("a non-critical runtime-schedule factory failure must not abort");
    let report = runtime.build_report();
    let failure = report
        .failed
        .iter()
        .find(|failure| failure.id == SCHEDULE_PLUGIN_ID)
        .expect("runtime-schedule is reported as failed");
    assert!(failure.error.contains("every"), "{}", failure.error);
    assert!(runtime.service::<ScheduleService>().is_none());
}

/// 记录状态变化与刷新的驱动；到点触发的结果由测试预设。
struct RecordingDriver {
    changes: Mutex<Vec<SchedulesChanged>>,
    sessions: AtomicU64,
}

impl RecordingDriver {
    fn new() -> Self {
        Self {
            changes: Mutex::new(Vec::new()),
            sessions: AtomicU64::new(0),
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

    fn sessions(&self) -> u64 {
        self.sessions.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl ScheduleDriver for RecordingDriver {
    async fn run_fire(&self, _fire: &DueFire, _cancel: &CancelSlot) -> FireOutcome {
        FireOutcome::finished("sess-runtime-schedule", false)
    }

    fn schedules_changed(&self, change: &SchedulesChanged) {
        self.changes.lock().expect("changes").push(change.clone());
    }

    fn sessions_changed(&self) {
        self.sessions.fetch_add(1, Ordering::SeqCst);
    }
}

// 从 Runtime 取到的服务能完成整条触发编排：先持久化再触发、收尾审计、通知宿主。
#[tokio::test]
async fn a_due_schedule_from_the_runtime_service_fires_through_its_driver() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.schedule_service = Some(ScheduleService::with_clock(dir.path(), fixed_clock(0)));
    let runtime = Runtime::assemble_with(&config, &standard_layers(dir.path()))
        .await
        .expect("standard layers assemble");
    let service = runtime
        .service::<ScheduleService>()
        .expect("schedule service");

    let schedule = service
        .create("beat", Some(10), None, None)
        .expect("create schedule");
    let fires = service.tick(35);
    assert_eq!(fires.len(), 1, "错过的槽位合并成一次");
    assert_eq!(fires[0].missed, 2);
    assert_eq!(fires[0].scheduled_for, 10);

    let driver = Arc::new(RecordingDriver::new());
    let task = service
        .begin_dispatch(driver.clone(), fires[0].clone())
        .expect("dispatch due schedule");
    assert!(service.is_running(&schedule.id));
    assert!(
        service
            .begin_dispatch(driver.clone(), fires[0].clone())
            .is_none(),
        "同一任务不重叠启动"
    );
    task.run().await;

    assert!(!service.is_running(&schedule.id));
    assert_eq!(driver.phases(), vec!["started", "finished"]);
    assert_eq!(driver.sessions(), 1);

    let records = read_fire_records(dir.path());
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["type"], serde_json::json!("schedule.fired"));
    assert_eq!(records[0]["schedule"], serde_json::json!(schedule.id));
    assert_eq!(
        records[0]["session"],
        serde_json::json!("sess-runtime-schedule")
    );
    assert_eq!(records[0]["scheduledFor"], serde_json::json!(10));
    assert_eq!(records[0]["missed"], serde_json::json!(2));
    assert_eq!(records[0]["source"], serde_json::json!("schedule"));
    assert_eq!(records[0]["approval"], serde_json::json!("allow"));

    // 任务表已记录触发；同一槽位不会再排一次。
    let table: Vec<Schedule> =
        serde_json::from_str(&std::fs::read_to_string(schedules_path(dir.path())).expect("table"))
            .expect("table json");
    assert_eq!(table[0].last_fired, Some(35));
    assert_eq!(table[0].next_at, Some(45));
    assert!(service.tick(35).is_empty());
}
