//! 每会话一个运行槽：桌面端并行多会话的登记表。
//!
//! 引擎本身已经是「一轮 = 一份独立 runtime + 一个独立 writer + 一个取消令牌」，
//! 桌面端过去把它们压成进程级单例，于是只能一次跑一轮。这里把那一份状态按会话拆开：
//! 同一会话严格串行（[`SessionSlot::try_begin`] 的 CAS），不同会话互不影响。
//!
//! 槽位只活在内存里：崩溃后重启表为空，历史仍以 JSONL 为准（日志是唯一事实）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use drust_headless::{CancelToken, HeadlessConfig, TurnEvent};
use serde::Serialize;

/// 同时运行的轮次上限。
///
/// 到上限时新提交直接拒绝而不是排队：排队会让「窗口里到底在跑什么」变得难以解释，
/// 而且每个在跑的轮次都在花 token 与磁盘。
pub const MAX_CONCURRENT_TURNS: usize = 4;
/// 空闲槽的保留时长；超过且不在运行的槽会被清掉（只清内存，不删日志）。
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// 空闲槽的硬上限，避免长时间开着窗口时表无界增长。
pub const MAX_IDLE_SLOTS: usize = 20;

/// 提交被拒的两种原因；文案由命令层转成字符串给 UI。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitError {
    /// 同一会话已经有一轮在跑。
    Busy {
        /// 会话 id（草稿会话是 `draft:...`）。
        session: String,
    },
    /// 全局并发已满。
    TooManyRuns {
        /// 当前上限。
        limit: usize,
    },
}

impl std::fmt::Display for SubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy { session } => write!(f, "会话 {session} 正在运行，先停止或等待"),
            Self::TooManyRuns { limit } => {
                write!(f, "同时最多运行 {limit} 轮，等其中一轮结束再提交")
            }
        }
    }
}

impl std::error::Error for SubmitError {}

/// 这一轮由谁发起；运行列表用它区分交互轮与定时任务。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotKind {
    /// 用户在窗口里提交的一轮。
    User,
    /// 计划任务触发的一轮（`schedule` 是任务 id）。
    Schedule {
        /// 任务 id。
        schedule: String,
    },
}

impl SlotKind {
    /// 稳定字符串，进 IPC 与运行列表。
    pub fn label(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Schedule { .. } => "schedule",
        }
    }
}

/// 运行列表的一行（`turn_running` 命令的返回值）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunInfo {
    /// 事件路由键：客户端按它把事件归位。
    pub session_id: String,
    /// 最近一次 turn 的 run id；事件到达之前可能还没有。
    pub run_id: Option<String>,
    /// 会话标题（草稿会话没有）。
    pub title: Option<String>,
    /// 提交时刻（Unix 毫秒）。
    pub started_at: i64,
    /// `user` 或 `schedule`。
    pub kind: &'static str,
    /// 计划任务的 id；交互轮为 None。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<String>,
}

/// 一个会话的运行态：配置快照、取消令牌、最近一次 run 与活动时间。
pub struct SessionSlot {
    session_id: Mutex<String>,
    config: Mutex<HeadlessConfig>,
    cancel: Mutex<CancelToken>,
    running: AtomicBool,
    run_id: Mutex<Option<String>>,
    title: Mutex<Option<String>>,
    kind: Mutex<SlotKind>,
    started_at: Mutex<i64>,
    last_active: Mutex<Instant>,
}

impl SessionSlot {
    /// 建一个尚未运行的槽；`config` 是提交时冻结的快照。
    pub fn new(session_id: String, config: HeadlessConfig, title: Option<String>) -> Self {
        Self {
            session_id: Mutex::new(session_id),
            config: Mutex::new(config),
            cancel: Mutex::new(CancelToken::new()),
            running: AtomicBool::new(false),
            run_id: Mutex::new(None),
            title: Mutex::new(title),
            kind: Mutex::new(SlotKind::User),
            started_at: Mutex::new(0),
            last_active: Mutex::new(Instant::now()),
        }
    }

    /// 当前键；草稿会话会在轮次结束后改成真实 id。
    pub fn session_id(&self) -> String {
        self.session_id
            .lock()
            .map(|id| id.clone())
            .unwrap_or_default()
    }

    /// 这一轮要用的配置快照。
    pub fn config(&self) -> Option<HeadlessConfig> {
        self.config.lock().ok().map(|config| config.clone())
    }

    /// 用新的设置快照替换配置；只在下一次提交时调用。
    pub fn set_config(&self, config: HeadlessConfig) {
        if let Ok(mut slot) = self.config.lock() {
            *slot = config;
        }
    }

    /// 取消令牌的副本（取消的是「当前这一轮」）。
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel
            .lock()
            .map(|token| token.clone())
            .unwrap_or_else(|_| CancelToken::new())
    }

    /// 把令牌指向即将开始的一轮。
    pub fn set_cancel(&self, token: CancelToken) {
        if let Ok(mut slot) = self.cancel.lock() {
            *slot = token;
        }
    }

    /// 是否正在跑。
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// 记录最近一次活动时间；提交与结束都算。
    pub fn touch(&self) {
        if let Ok(mut slot) = self.last_active.lock() {
            *slot = Instant::now();
        }
    }

    /// 最近一次活动时间。
    pub fn last_active(&self) -> Instant {
        self.last_active
            .lock()
            .map(|slot| *slot)
            .unwrap_or_else(|_| Instant::now())
    }

    /// 替换标题（例如自动起标题写回之后）。
    pub fn set_title(&self, title: Option<String>) {
        if let Ok(mut slot) = self.title.lock() {
            *slot = title;
        }
    }

    /// CAS 抢占：成功返回 true，说明这一轮由调用方负责 `end`。
    fn try_begin(&self, kind: SlotKind, started_at: i64) -> bool {
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        if let Ok(mut slot) = self.kind.lock() {
            *slot = kind;
        }
        if let Ok(mut slot) = self.started_at.lock() {
            *slot = started_at;
        }
        if let Ok(mut slot) = self.run_id.lock() {
            *slot = None;
        }
        self.touch();
        true
    }

    /// 释放槽位并刷新活动时间。
    fn release(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.touch();
    }

    /// 运行列表的一行；不在运行时返回 None。
    fn run_info(&self) -> Option<RunInfo> {
        if !self.is_running() {
            return None;
        }
        let kind = self
            .kind
            .lock()
            .map(|kind| kind.clone())
            .unwrap_or(SlotKind::User);
        Some(RunInfo {
            session_id: self.session_id(),
            run_id: self.run_id.lock().ok().and_then(|slot| slot.clone()),
            title: self.title.lock().ok().and_then(|slot| slot.clone()),
            started_at: self.started_at.lock().map(|slot| *slot).unwrap_or(0),
            kind: kind.label(),
            schedule_id: match kind {
                SlotKind::User => None,
                SlotKind::Schedule { schedule } => Some(schedule),
            },
        })
    }
}

/// 进程内全部会话槽；由 Tauri 托管，命令通过它路由。
pub struct SessionRegistry {
    slots: Mutex<HashMap<String, Arc<SessionSlot>>>,
    max_concurrent: usize,
}

impl SessionRegistry {
    /// 不绑窗口的登记表（测试与无 GUI 场景）。
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            max_concurrent: max_concurrent.max(1),
        }
    }

    /// 取或建一个会话槽；命中时用新快照替换配置与标题。
    pub fn slot_for(
        &self,
        session_id: &str,
        config: HeadlessConfig,
        title: Option<String>,
    ) -> Arc<SessionSlot> {
        let mut slots = match self.slots.lock() {
            Ok(slots) => slots,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(slot) = slots.get(session_id) {
            slot.set_config(config);
            if title.is_some() {
                slot.set_title(title);
            }
            return Arc::clone(slot);
        }
        let slot = Arc::new(SessionSlot::new(session_id.to_string(), config, title));
        slots.insert(session_id.to_string(), Arc::clone(&slot));
        slot
    }

    /// 找一个已存在的槽。
    pub fn slot(&self, session_id: &str) -> Option<Arc<SessionSlot>> {
        self.slots
            .lock()
            .ok()
            .and_then(|slots| slots.get(session_id).cloned())
    }

    /// 抢占一轮；同会话第二次提交得到 [`SubmitError::Busy`]，全局满得到
    /// [`SubmitError::TooManyRuns`]。计数与 CAS 在同一把锁里完成，两个并发提交不会同时通过。
    pub fn begin(
        &self,
        slot: &Arc<SessionSlot>,
        kind: SlotKind,
        started_at: i64,
    ) -> Result<(), SubmitError> {
        let slots = match self.slots.lock() {
            Ok(slots) => slots,
            Err(poisoned) => poisoned.into_inner(),
        };
        let running = slots.values().filter(|slot| slot.is_running()).count();
        if running >= self.max_concurrent {
            return Err(SubmitError::TooManyRuns {
                limit: self.max_concurrent,
            });
        }
        if !slot.try_begin(kind, started_at) {
            return Err(SubmitError::Busy {
                session: slot.session_id(),
            });
        }
        Ok(())
    }

    /// 结束一轮，释放槽位。
    pub fn end(&self, slot: &Arc<SessionSlot>) {
        slot.release();
    }

    /// 草稿会话拿到真实 id 后迁移键；旧键不存在时什么也不做。
    pub fn rekey(&self, old: &str, new: &str) {
        if old == new {
            return;
        }
        let Ok(mut slots) = self.slots.lock() else {
            return;
        };
        let Some(slot) = slots.remove(old) else {
            return;
        };
        if let Ok(mut id) = slot.session_id.lock() {
            *id = new.to_string();
        }
        slots.insert(new.to_string(), slot);
    }

    /// 移除一个会话槽（删除会话时用）；还在跑就先取消。
    pub fn remove(&self, session_id: &str) -> Option<Arc<SessionSlot>> {
        let slot = self
            .slots
            .lock()
            .ok()
            .and_then(|mut slots| slots.remove(session_id));
        if let Some(slot) = &slot {
            let _ = slot.cancel_token().cancel();
        }
        slot
    }

    /// 取消某个会话正在跑的一轮。
    ///
    /// 只要该会话确实在跑就返回 true：取消令牌可能还没绑定到 loop（刚提交的瞬间），
    /// 那时 cancel 本身是空操作，但对用户来说“这个会话正在停”仍然是事实。
    pub fn abort(&self, session_id: &str) -> bool {
        let Some(slot) = self.slot(session_id) else {
            return false;
        };
        if !slot.is_running() {
            return false;
        }
        let _ = slot.cancel_token().cancel();
        true
    }

    /// `Some(id)` 停一个会话，`None` 停全部（老窗口只有一个停止按钮）。
    pub fn abort_any(&self, session_id: Option<&str>) -> bool {
        match session_id {
            Some(id) => self.abort(id),
            None => {
                let was_running = self.running_count() > 0;
                self.abort_all();
                was_running
            }
        }
    }

    /// 取消全部在跑的轮次（退出或关闭窗口时）。
    pub fn abort_all(&self) {
        if let Ok(slots) = self.slots.lock() {
            for slot in slots.values() {
                if slot.is_running() {
                    let _ = slot.cancel_token().cancel();
                }
            }
        }
    }

    /// 在跑的轮数。
    pub fn running_count(&self) -> usize {
        self.slots
            .lock()
            .map(|slots| slots.values().filter(|slot| slot.is_running()).count())
            .unwrap_or(0)
    }

    /// 运行列表（按提交时间升序，UI 按到达顺序展示）。
    pub fn running(&self) -> Vec<RunInfo> {
        let mut rows: Vec<RunInfo> = self
            .slots
            .lock()
            .map(|slots| slots.values().filter_map(|slot| slot.run_info()).collect())
            .unwrap_or_default();
        rows.sort_by_key(|row| row.started_at);
        rows
    }

    /// `Some(id)` 查该会话，`None` 查全局是否有轮次在跑。
    pub fn is_running(&self, session_id: Option<&str>) -> bool {
        match session_id {
            Some(id) => self.slot(id).is_some_and(|slot| slot.is_running()),
            None => self.running_count() > 0,
        }
    }

    /// 清理空闲槽：超过 [`IDLE_TIMEOUT`] 且不在运行，或空闲数超过 [`MAX_IDLE_SLOTS`]。
    ///
    /// 返回清掉的键，便于日志与测试断言。
    pub fn sweep_idle(&self, now: Instant) -> Vec<String> {
        let Ok(mut slots) = self.slots.lock() else {
            return Vec::new();
        };
        let mut idle: Vec<(String, Instant)> = slots
            .iter()
            .filter(|(_, slot)| !slot.is_running())
            .map(|(key, slot)| (key.clone(), slot.last_active()))
            .collect();
        idle.sort_by_key(|(_, last)| *last);
        let mut removed = Vec::new();
        for (index, (key, last)) in idle.into_iter().enumerate() {
            let too_old = now.saturating_duration_since(last) > IDLE_TIMEOUT;
            let over_cap = index < slots.len().saturating_sub(MAX_IDLE_SLOTS);
            if too_old || over_cap {
                slots.remove(&key);
                removed.push(key);
            }
        }
        removed
    }
}

/// 全局 `turn-event` 的负载：事件 + 路由键。
///
/// 命令层在转发事件时也用它，保证 Channel 与全局事件两条路径的 JSON 完全一致。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEventEnvelope<'a> {
    /// 事件所属会话。
    pub session_id: &'a str,
    /// turn 事件本体（与 Channel 收到的结构相同）。
    pub event: &'a TurnEvent,
}

/// 当前 Unix 毫秒，用于运行列表的开始时间。
pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}
#[cfg(test)]
mod tests {
    //! 槽位语义的单元测试：同会话串行、跨会话并行、上限、清理与取消隔离。

    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use drust_headless::CancelToken;

    use super::*;
    use crate::settings::Settings;

    // 配置只需要可构造：这些测试不发请求，provider 字段留着默认值即可。
    fn config() -> HeadlessConfig {
        crate::state::build_config(&PathBuf::from("."), &Settings::default(), None, None)
            .expect("the default settings must build a config")
    }

    fn slot(registry: &SessionRegistry, id: &str) -> Arc<SessionSlot> {
        registry.slot_for(id, config(), Some(format!("会话 {id}")))
    }

    #[test]
    fn the_same_session_cannot_run_twice() {
        let registry = SessionRegistry::new(4);
        let slot = slot(&registry, "a");
        registry
            .begin(&slot, SlotKind::User, 1)
            .expect("first begin");
        let err = registry
            .begin(&slot, SlotKind::User, 2)
            .expect_err("second begin");
        assert_eq!(
            err,
            SubmitError::Busy {
                session: "a".to_string()
            }
        );
        assert!(err.to_string().contains('a'));
        assert_eq!(registry.running_count(), 1);
    }

    #[test]
    fn different_sessions_run_in_parallel() {
        let registry = SessionRegistry::new(4);
        let a = slot(&registry, "a");
        let b = slot(&registry, "b");
        registry.begin(&a, SlotKind::User, 1).expect("a");
        registry.begin(&b, SlotKind::User, 2).expect("b");
        assert_eq!(registry.running_count(), 2);
        assert_eq!(registry.running().len(), 2);
        assert_eq!(registry.running()[0].session_id, "a");
        assert_eq!(registry.running()[1].session_id, "b");
    }

    #[test]
    fn aborting_one_session_leaves_the_other_alone() {
        let registry = SessionRegistry::new(4);
        let a = slot(&registry, "a");
        let b = slot(&registry, "b");
        let flag_a = Arc::new(AtomicBool::new(false));
        let flag_b = Arc::new(AtomicBool::new(false));
        let token_a = CancelToken::new();
        token_a.bind(Arc::clone(&flag_a));
        let token_b = CancelToken::new();
        token_b.bind(Arc::clone(&flag_b));
        a.set_cancel(token_a);
        b.set_cancel(token_b);
        registry.begin(&a, SlotKind::User, 1).expect("a");
        registry.begin(&b, SlotKind::User, 2).expect("b");

        assert!(registry.abort("a"));
        assert!(flag_a.load(Ordering::SeqCst));
        assert!(!flag_b.load(Ordering::SeqCst));
        assert!(registry.is_running(Some("b")));
        // 取消只是请求：槽要等那一轮收尾、调用 end 才会释放。
        assert!(registry.is_running(Some("a")));
        registry.end(&a);
        assert!(!registry.is_running(Some("a")));
    }

    #[test]
    fn the_concurrency_limit_rejects_a_second_session() {
        let registry = SessionRegistry::new(1);
        let a = slot(&registry, "a");
        let b = slot(&registry, "b");
        registry.begin(&a, SlotKind::User, 1).expect("a");
        let err = registry.begin(&b, SlotKind::User, 2).expect_err("b");
        assert_eq!(err, SubmitError::TooManyRuns { limit: 1 });
    }

    #[test]
    fn a_finished_turn_frees_the_slot() {
        let registry = SessionRegistry::new(1);
        let a = slot(&registry, "a");
        registry.begin(&a, SlotKind::User, 1).expect("first");
        registry.end(&a);
        assert!(!registry.is_running(None));
        registry.begin(&a, SlotKind::User, 2).expect("second");
    }

    #[test]
    fn sweeping_drops_idle_slots_but_keeps_running_ones() {
        let registry = SessionRegistry::new(4);
        let idle = slot(&registry, "idle");
        let running = slot(&registry, "running");
        registry
            .begin(&running, SlotKind::User, 1)
            .expect("running");
        let now = Instant::now();
        if let Ok(mut last) = idle.last_active.lock() {
            *last = now - IDLE_TIMEOUT - Duration::from_secs(1);
        }
        let removed = registry.sweep_idle(now);
        assert_eq!(removed, vec!["idle".to_string()]);
        assert!(registry.slot("idle").is_none());
        assert!(registry.slot("running").is_some());
    }

    #[test]
    fn rekeying_moves_a_draft_onto_its_real_session() {
        let registry = SessionRegistry::new(4);
        let draft = slot(&registry, "draft:1");
        registry.begin(&draft, SlotKind::User, 1).expect("draft");
        registry.rekey("draft:1", "session-real");
        assert!(registry.slot("draft:1").is_none());
        let moved = registry.slot("session-real").expect("rekeyed slot");
        assert_eq!(moved.session_id(), "session-real");
        assert!(moved.is_running());
        registry.end(&moved);
    }

    #[test]
    fn removing_a_session_cancels_its_running_turn() {
        let registry = SessionRegistry::new(4);
        let a = slot(&registry, "a");
        let flag = Arc::new(AtomicBool::new(false));
        let token = CancelToken::new();
        token.bind(Arc::clone(&flag));
        a.set_cancel(token);
        registry.begin(&a, SlotKind::User, 1).expect("a");
        assert!(registry.remove("a").is_some());
        assert!(flag.load(Ordering::SeqCst));
        assert_eq!(registry.running_count(), 0);
    }

    #[test]
    fn abort_all_stops_every_running_slot() {
        let registry = SessionRegistry::new(4);
        let mut flags = Vec::new();
        for id in ["a", "b"] {
            let slot = slot(&registry, id);
            let flag = Arc::new(AtomicBool::new(false));
            let token = CancelToken::new();
            token.bind(Arc::clone(&flag));
            slot.set_cancel(token);
            registry.begin(&slot, SlotKind::User, 1).expect("begin");
            flags.push(flag);
        }
        registry.abort_all();
        assert!(flags.iter().all(|flag| flag.load(Ordering::SeqCst)));
    }

    #[test]
    fn the_running_list_reports_the_schedule_kind() {
        let registry = SessionRegistry::new(4);
        let slot = slot(&registry, "sched");
        registry
            .begin(
                &slot,
                SlotKind::Schedule {
                    schedule: "morning".to_string(),
                },
                7,
            )
            .expect("begin");
        let rows = registry.running();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "schedule");
        assert_eq!(rows[0].schedule_id.as_deref(), Some("morning"));
        assert_eq!(rows[0].started_at, 7);
    }
}
