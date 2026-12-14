//! 调度规则与持久化的契约测试：下次触发计算、校验、暂停、错过合并、原子持久化与
//! 损坏文件、触发审计日志轮转。
//!
//! 不变量：不读系统时钟、不访问网络、每个用例独立临时目录。

use std::fs;

use drust_schedule::{
    append_fire, fires_path, schedules_path, DueFire, FireRecord, Schedule, ScheduleStore,
    FIRES_MAX_BYTES,
};

// 每日型任务跨天计算用；测试里独立定义，避免暴露实现常量。
const SECS_PER_DAY: i64 = 86_400;

fn store_at(dir: &std::path::Path, now: i64) -> ScheduleStore {
    ScheduleStore::load_at(dir, now)
}

// ---- 下次触发计算 ----

#[test]
fn next_at_for_an_interval_counts_from_now() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
    let schedule = store
        .create("ping", Some(60), None, None, 1_000)
        .expect("create");
    assert_eq!(schedule.next_at, Some(1_060));
    assert_eq!(schedule.every_secs, Some(60));
    assert_eq!(schedule.at, None);
    assert_eq!(schedule.utc_offset_secs, None);
    assert!(!schedule.paused);
    assert!(!schedule.running);
}

#[test]
fn next_at_for_a_daily_time_rolls_to_tomorrow() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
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
}

#[test]
fn a_local_time_of_day_is_converted_with_the_recorded_offset() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
    // UTC 00:00 时 +08:00 的当地时间是 08:00，所以当地 09:00 对应 UTC 01:00。
    let schedule = store
        .create("standup", None, Some("09:00".into()), Some(8 * 3600), 0)
        .expect("create");
    assert_eq!(schedule.next_at, Some(3_600));
    assert_eq!(schedule.utc_offset_secs, Some(28_800));
    // 偏移随任务落盘，重启后仍按本地时间换算。
    let reloaded = store_at(dir.path(), 0);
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
}

// ---- 参数校验 ----

#[test]
fn invalid_schedules_are_rejected() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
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
}

// ---- 编辑 ----

#[test]
fn update_replaces_the_cadence_and_recomputes_next_at() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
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
}

// ---- 暂停与恢复 ----

#[test]
fn paused_schedules_never_fire() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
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
}

// ---- 错过槽位合并 ----

#[test]
fn missed_occurrences_collapse_into_one_catch_up() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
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
}

// 先持久化再触发：写盘失败时不返回到期任务，也不推进内存里的下一次触发。
#[test]
fn a_failed_persist_never_fires_the_slot() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
    store
        .create("beat", Some(10), None, None, 0)
        .expect("create");
    let path = schedules_path(dir.path());
    fs::remove_file(&path).expect("remove table file");
    // 用一个同名目录让原子 rename 失败，模拟写盘失败。
    fs::create_dir(&path).expect("block the table path");
    let before = store.schedules()[0].clone();

    let fires = store.take_due(20);

    assert!(fires.is_empty(), "unpersisted slots must not fire");
    assert_eq!(store.schedules()[0], before, "memory must roll back");
}

#[test]
fn missed_daily_occurrences_collapse_into_one_catch_up() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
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
}

// ---- 触发节奏（槽位层）----

#[test]
fn two_second_interval_fires_twice_in_five_seconds() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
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
}

// ---- 持久化与损坏文件 ----

#[test]
fn persist_round_trips_the_table() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut store = store_at(dir.path(), 0);
    let first = store
        .create("first", Some(90), None, None, 1_000)
        .expect("create first");
    let second = store
        .create("second", None, Some("23:30".into()), None, 1_000)
        .expect("create second");
    let path = schedules_path(dir.path());
    let bytes = fs::read(&path).expect("read table");
    assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]), "no BOM");
    let reloaded = store_at(dir.path(), 1_000);
    assert_eq!(reloaded.schedules(), &[first.clone(), second.clone()]);
    // 暂停状态能跨重启保留。
    let paused_at = store.toggle(&first.id, Some(true), 2_000).expect("pause");
    assert_eq!(paused_at.next_at, None);
    let reloaded = store_at(dir.path(), 2_000);
    assert!(reloaded.schedules()[0].paused);
    assert_eq!(reloaded.schedules()[0].next_at, None);
    // 删除同样会落盘。
    assert!(store.delete(&second.id).expect("delete"));
    assert!(!store.delete(&second.id).expect("delete again"));
    let reloaded = store_at(dir.path(), 2_000);
    assert_eq!(reloaded.schedules().len(), 1);
}

#[test]
fn a_corrupt_table_reads_as_empty() {
    let dir = tempfile::tempdir().expect("temp dir");
    fs::write(schedules_path(dir.path()), b"{not json").expect("write corrupt");
    let store = store_at(dir.path(), 0);
    assert!(store.schedules().is_empty());
}

// ---- 触发审计日志轮转 ----

#[test]
fn the_fire_log_rotates_when_it_grows_too_large() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = fires_path(dir.path());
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
        dir.path(),
        &FireRecord::failed(&schedule, &fire, "boom".to_string()),
    );
    let backup = path.with_extension("jsonl.1");
    assert!(backup.exists(), "oversized log rotated");
    assert_eq!(
        fs::metadata(&backup).expect("backup meta").len(),
        FIRES_MAX_BYTES + 1
    );
    let lines = fs::read_to_string(&path)
        .expect("read log")
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 1, "rotated log holds exactly the new line");
    let record: serde_json::Value = serde_json::from_str(&lines[0]).expect("fire json");
    assert_eq!(record["type"], serde_json::json!("schedule.fired"));
    assert_eq!(record["error"], serde_json::json!("boom"));
}
