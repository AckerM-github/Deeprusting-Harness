//! Core value types shared by every DeepRusting crate.
//!
//! This crate is deliberately dependency-light and I/O-free: ids, the native
//! message model, and time helpers. Everything here serialises to the exact
//! shapes frozen by the native session schema, so a value that round-trips
//! through JSON here round-trips through the session log.

pub mod error;
pub mod ids;
pub mod message;
pub mod time;

pub use error::{CoreError, Result};
pub use ids::{CallId, MessageId, RunId, SessionId, StepId, TraceId, TurnId};
pub use message::{MediaType, Message, MessageSource, Part, Role};
pub use time::now_ms;
