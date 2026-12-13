//! The schedule host: a small JSON table plus the ticker that fires it.
//!
//! Schedules live in `<data_dir>/schedules.json` and every timestamp is UTC
//! seconds since the Unix epoch. The same types cross the Tauri IPC boundary
//! into the settings dialog, so all fields serialize in camelCase.
//!
//! The ticker is the only writer: on a due entry it records `last_fired` and
//! the recomputed `next_at` *before* spawning the turn, which debounces a
//! second tick while the first run is still starting. Several missed
//! occurrences collapse into one catch-up run and the skipped count is
//! reported as `missed` instead of replaying every slot.
//!
//! There is no OS-level scheduler here: schedules only fire while the desktop
//! app is running. `start` and `stop` keep that lifetime tied to the window.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::state::AppState;

/// File inside the data directory that holds the schedule table.
const SCHEDULES_FILE: &str = "schedules.json";
/// Desktop-owned correlation log; the session event enum has no schedule kind.
const FIRES_FILE: &str = "schedule-fires.jsonl";
/// How often the ticker looks for due entries.
const TICK: Duration = Duration::from_secs(30);
const SECS_PER_DAY: i64 = 86_400;
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Current UTC time in whole seconds.
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Path of the schedule table inside a data directory.
pub fn schedules_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SCHEDULES_FILE)
}

/// Path of the fired-correlation log inside a data directory.
pub fn fires_path(data_dir: &Path) -> PathBuf {
    data_dir.join(FIRES_FILE)
}

/// One scheduled prompt.
///
/// Exactly one of `every_secs` (a fixed interval) and `at` (a daily HH:MM in
/// UTC) is set. `next_at` is authoritative while present: `None` means the
/// entry is paused or has not been computed yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub every_secs: Option<u64>,
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub last_fired: Option<i64>,
    #[serde(default)]
    pub next_at: Option<i64>,
}

impl Schedule {
    /// Next occurrence strictly after `base`.
    ///
    /// An interval advances by its own length; a daily time moves to the next
    /// matching day, never the current one, so a fire cannot repeat the slot it
    /// was just recorded for.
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

    /// Recompute `next_at` for the schedule's stored fields at `now`.
    fn compute_next_at(&self, now: i64) -> Option<i64> {
        if self.paused {
            return None;
        }
        let base = self.last_fired.unwrap_or(now);
        self.next_after(base)
    }

    /// Whether this entry is due at `now`, and how many extra occurrences were
    /// skipped between the stored `next_at` and now.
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

    /// Record a fire at `now` before the turn is spawned.
    fn mark_fired(&mut self, now: i64) {
        self.last_fired = Some(now);
        self.next_at = self.next_after(now);
    }
}

/// One due entry, captured with its schedule so the ticker can spawn a turn.
#[derive(Debug, Clone)]
pub struct DueFire {
    pub schedule: Schedule,
    /// The slot this catch-up run stands in for.
    pub scheduled_for: i64,
    /// Occurrences skipped beyond the one being caught up.
    pub missed: u32,
}

/// The JSON table. A missing or corrupt file reads as an empty table rather
/// than preventing the window from starting.
pub struct ScheduleStore {
    path: PathBuf,
    schedules: Vec<Schedule>,
}

impl ScheduleStore {
    /// Load the table for `data_dir`, recomputing missing next times.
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

    /// Path of the backing file.
    /// Every schedule, in insertion order.
    pub fn schedules(&self) -> &[Schedule] {
        &self.schedules
    }

    /// Add a schedule. `every_secs` and `at` are mutually exclusive.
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

    /// Pause, resume, or (with `None`) flip a schedule.
    ///
    /// Resuming never replays the paused gap: the next run is computed from
    /// now, while `last_fired` stays as the last real run for display.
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

    /// Remove a schedule. Returns whether the id was present.
    pub fn delete(&mut self, id: &str) -> Result<bool, String> {
        let before = self.schedules.len();
        self.schedules.retain(|schedule| schedule.id != id);
        if self.schedules.len() == before {
            return Ok(false);
        }
        self.persist()?;
        Ok(true)
    }

    /// Mark every due entry as fired and return them.
    ///
    /// The table is persisted before the caller spawns any turn, so a crash
    /// between marking and firing cannot double-run the same slot.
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

    /// Write the table atomically: temp file in the same directory, then rename.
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

/// Process-wide owner of the schedule table and the ticker lifetime.
pub struct ScheduleHost {
    store: Mutex<ScheduleStore>,
    shutdown: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
}

impl ScheduleHost {
    /// Load the table and leave the ticker stopped.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            store: Mutex::new(ScheduleStore::load(data_dir)),
            shutdown: Mutex::new(None),
        }
    }

    /// Every schedule, in insertion order.
    pub fn list(&self) -> Vec<Schedule> {
        self.lock()
            .map(|store| store.schedules().to_vec())
            .unwrap_or_default()
    }

    /// Add a schedule; see [`ScheduleStore::create`].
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

    /// Pause or resume a schedule; `None` flips the current state.
    pub fn toggle(&self, id: &str, paused: Option<bool>) -> Result<Schedule, String> {
        let mut store = self
            .lock()
            .map_err(|_| "the schedule table is unavailable".to_string())?;
        store.toggle(id, paused, now_secs())
    }

    /// Delete a schedule. Returns whether the id existed.
    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let mut store = self
            .lock()
            .map_err(|_| "the schedule table is unavailable".to_string())?;
        store.delete(id)
    }

    /// Mark due entries as fired. Exposed for the ticker and for tests.
    pub fn tick(&self, now: i64) -> Vec<DueFire> {
        self.lock()
            .map(|mut store| store.take_due(now))
            .unwrap_or_default()
    }

    /// Start the 30s ticker. A previous ticker is stopped first.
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

    /// Ask the ticker to stop. Safe to call when it was never started.
    pub fn stop(&self) {
        if let Ok(mut slot) = self.shutdown.lock() {
            if let Some(tx) = slot.take() {
                let _ = tx.send(true);
            }
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, ScheduleStore>, ()> {
        self.store.lock().map_err(|_| ())
    }
}

/// Spawn one scheduled turn. The ticker is never blocked by the model call.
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

/// One line of the desktop-owned correlation log.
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

/// Parse `HH:MM` into seconds after midnight.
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

/// Canonical `HH:MM` form of a stored time of day.
fn normalize_at(value: &str) -> Result<String, String> {
    let secs = parse_at(value)?;
    Ok(format!("{:02}:{:02}", secs / 3600, (secs % 3600) / 60))
}

fn new_id(now: i64) -> String {
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!("sch-{:x}-{seq:x}", now.max(0))
}

#[cfg(test)]
mod tests {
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
        // 00:00 UTC -> 09:00 the same day.
        let schedule = store
            .create("standup", None, Some("09:00".to_string()), 0)
            .expect("create");
        assert_eq!(schedule.next_at, Some(32_400));
        // 10:00 UTC -> the next matching slot is tomorrow.
        let later = store
            .create("later", None, Some("9:5".to_string()), 36_000)
            .expect("create");
        assert_eq!(later.at.as_deref(), Some("09:05"));
        // 09:05 is 32_700s into the day; the 10:00 base is already past it.
        assert_eq!(later.next_at, Some(32_700 + SECS_PER_DAY));
        let _ = fs::remove_dir_all(dir);
    }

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

    #[test]
    fn missed_occurrences_collapse_into_one_catch_up() {
        let (dir, mut store) = store("missed");
        let schedule = store.create("tick", Some(10), None, 0).expect("create");
        assert_eq!(schedule.next_at, Some(10));
        // now=35: slots 10, 20, 30 were due; one catch-up run, 2 skipped.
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
        // A 100ms-ish tick over five seconds would hit the 2s and 4s slots.
        assert_eq!(fired_at, vec![2, 4]);
        let _ = fs::remove_dir_all(dir);
    }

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
        // A pause survives a restart.
        let paused_at = store.toggle(&first.id, Some(true), 2_000).expect("pause");
        assert_eq!(paused_at.next_at, None);
        let reloaded = ScheduleStore::load(&dir);
        assert!(reloaded.schedules()[0].paused);
        assert_eq!(reloaded.schedules()[0].next_at, None);
        // Deletes are persisted too.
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
