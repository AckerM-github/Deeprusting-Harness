//! 事件信封：seq、ts、关联 ID 与带类型的载荷。
//!
//! 信封负责三件与载荷无关的事：给事件定位（seq 从 1 连续递增）、给事件定时
//! （ts 为非负且不倒退的 UTC 毫秒）、并强制每种事件必须/禁止携带哪些关联 ID。
//! 空白关联 ID 不会出现在线上，读取时按 `None` 处理。

use serde::{Deserialize, Serialize};

use drust_core::{RunId, StepId, TraceId, TurnId};

use crate::error::{Result, SessionError};
use crate::event::{Correlation, EventKind};

/// 事件携带的关联 ID；不存在的 ID 不会出现在线上。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventIds {
    /// 该事件所属的 run。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// 该事件所属的 turn。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// 该事件所属的 step。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<StepId>,
    /// 该事件所属的 trace。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<TraceId>,
}

impl EventIds {
    /// run 级事件使用的 ID 集合。
    pub fn run(run: RunId, trace: TraceId) -> Self {
        Self {
            run_id: Some(run),
            trace_id: Some(trace),
            ..Self::default()
        }
    }

    /// turn 级事件使用的 ID 集合。
    pub fn turn(run: RunId, turn: TurnId, trace: TraceId) -> Self {
        Self {
            run_id: Some(run),
            turn_id: Some(turn),
            trace_id: Some(trace),
            ..Self::default()
        }
    }

    /// step 级事件使用的 ID 集合。
    pub fn step(run: RunId, turn: TurnId, step: StepId, trace: TraceId) -> Self {
        Self {
            run_id: Some(run),
            turn_id: Some(turn),
            step_id: Some(step),
            trace_id: Some(trace),
        }
    }

    /// 按事件所属的关联组检查 ID 集合。
    ///
    /// # Errors
    ///
    /// 缺少该组必需的 ID，或携带了该组禁止的 ID 时返回一条静态原因字符串。
    pub fn check(&self, correlation: Correlation) -> std::result::Result<(), &'static str> {
        match correlation {
            Correlation::Free => Ok(()),
            Correlation::RunOnly => {
                if self.run_id.is_none() {
                    return Err("run-scoped events require run_id");
                }
                if self.trace_id.is_none() {
                    return Err("run-scoped events require trace_id");
                }
                if self.turn_id.is_some() || self.step_id.is_some() {
                    return Err("run-scoped events must not carry turn_id or step_id");
                }
                Ok(())
            }
            Correlation::TurnOnly => {
                if self.run_id.is_none() || self.turn_id.is_none() || self.trace_id.is_none() {
                    return Err("turn events require run_id, turn_id and trace_id");
                }
                if self.step_id.is_some() {
                    return Err("turn events must not carry step_id");
                }
                Ok(())
            }
            Correlation::StepOnly => {
                if self.run_id.is_none()
                    || self.turn_id.is_none()
                    || self.step_id.is_none()
                    || self.trace_id.is_none()
                {
                    return Err("step events require run_id, turn_id, step_id and trace_id");
                }
                Ok(())
            }
        }
    }
}

/// 会话日志的一行（header 之后）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// 1-based，连续递增，不允许空洞。
    pub seq: u64,
    /// UTC epoch 毫秒；同一会话内不倒退。
    pub ts: i64,
    /// 关联 ID。
    #[serde(flatten)]
    pub ids: EventIds,
    /// 载荷；向同一个 JSON 对象贡献 `type` 与 `data` 两个字段。
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    /// 围绕给定载荷构造事件。
    pub fn new(seq: u64, ts: i64, ids: EventIds, kind: EventKind) -> Self {
        Self { seq, ts, ids, kind }
    }

    /// 校验信封不变量。
    ///
    /// # Errors
    ///
    /// seq 为 0、ts 为负，或关联 ID 与事件类型不匹配时返回 [SessionError::Event]。
    pub fn validate(&self) -> Result<()> {
        let fail = |reason: String| SessionError::Event {
            seq: self.seq,
            reason,
        };
        if self.seq == 0 {
            return Err(fail("seq starts at 1".to_string()));
        }
        if self.ts < 0 {
            return Err(fail("ts must be >= 0".to_string()));
        }
        self.ids
            .check(self.kind.correlation())
            .map_err(|reason| fail(format!("{}: {reason}", self.kind.name())))?;
        Ok(())
    }

    /// 事件类型名。
    pub fn name(&self) -> &'static str {
        self.kind.name()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Empty;

    fn ids() -> EventIds {
        EventIds::step(RunId::new(), TurnId::new(), StepId::new(), TraceId::new())
    }

    // 信封与载荷拍平进同一个 JSON 对象：type 与 data 和 seq 同级。
    #[test]
    fn event_flattens_type_and_data_into_the_envelope() {
        let event = Event::new(
            1,
            1_700_000_000_000,
            ids(),
            EventKind::StepStarted(Empty {}),
        );
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains(r#""seq":1"#), "{json}");
        assert!(json.contains(r#""type":"step.started""#), "{json}");
        assert!(json.contains(r#""data":{}"#), "{json}");
        assert!(json.contains(r#""run_id":"run_"#), "{json}");
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event);
    }

    // 缺少必需关联 ID 的事件不允许写入。
    #[test]
    fn missing_correlation_ids_are_rejected() {
        let event = Event::new(1, 1, EventIds::default(), EventKind::StepStarted(Empty {}));
        assert!(event.validate().is_err());
    }

    // run 级事件带上 step_id 会破坏按 step 分组的语义，必须拒绝。
    #[test]
    fn run_events_must_not_carry_step_ids() {
        let ids = EventIds {
            step_id: Some(StepId::new()),
            ..EventIds::run(RunId::new(), TraceId::new())
        };
        let event = Event::new(
            1,
            1,
            ids,
            EventKind::RunStarted(crate::event::RunStartedData {
                provider: "p".into(),
                model: "m".into(),
            }),
        );
        assert!(event.validate().is_err());
    }

    // seq 从 1 开始，0 保留为“无事件”。
    #[test]
    fn seq_zero_is_rejected() {
        let event = Event::new(0, 1, ids(), EventKind::StepStarted(Empty {}));
        assert!(event.validate().is_err());
    }
}
