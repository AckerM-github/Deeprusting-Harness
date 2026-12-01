//! The event envelope: seq, ts, correlation ids, and the typed payload.

use serde::{Deserialize, Serialize};

use drust_core::{RunId, StepId, TraceId, TurnId};

use crate::error::{Result, SessionError};
use crate::event::{Correlation, EventKind};

/// Correlation ids carried by an event. Absent ids are omitted from the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventIds {
    /// Run this event belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Turn this event belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    /// Step this event belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<StepId>,
    /// Trace this event belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<TraceId>,
}

impl EventIds {
    /// Ids for a run-scoped event.
    pub fn run(run: RunId, trace: TraceId) -> Self {
        Self {
            run_id: Some(run),
            trace_id: Some(trace),
            ..Self::default()
        }
    }

    /// Ids for a turn-scoped event.
    pub fn turn(run: RunId, turn: TurnId, trace: TraceId) -> Self {
        Self {
            run_id: Some(run),
            turn_id: Some(turn),
            trace_id: Some(trace),
            ..Self::default()
        }
    }

    /// Ids for a step-scoped event.
    pub fn step(run: RunId, turn: TurnId, step: StepId, trace: TraceId) -> Self {
        Self {
            run_id: Some(run),
            turn_id: Some(turn),
            step_id: Some(step),
            trace_id: Some(trace),
        }
    }

    /// Check the id sets against the event's correlation group.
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

/// One line of a session log (after the header).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// 1-based, contiguous.
    pub seq: u64,
    /// UTC epoch milliseconds, non-decreasing within a session.
    pub ts: i64,
    /// Correlation ids.
    #[serde(flatten)]
    pub ids: EventIds,
    /// The payload; contributes `type` and `data` to the same object.
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    /// Build an event around a payload.
    pub fn new(seq: u64, ts: i64, ids: EventIds, kind: EventKind) -> Self {
        Self { seq, ts, ids, kind }
    }

    /// Validate the envelope invariants.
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

    /// The event type name.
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

    #[test]
    fn missing_correlation_ids_are_rejected() {
        let event = Event::new(1, 1, EventIds::default(), EventKind::StepStarted(Empty {}));
        assert!(event.validate().is_err());
    }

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

    #[test]
    fn seq_zero_is_rejected() {
        let event = Event::new(0, 1, ids(), EventKind::StepStarted(Empty {}));
        assert!(event.validate().is_err());
    }
}
