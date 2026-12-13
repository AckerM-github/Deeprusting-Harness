//! 所有 DeepRusting crate 共用的核心值类型。
//!
//! 本 crate 刻意保持依赖极少、不做 IO：只有 ID、原生消息模型与时间辅助函数。
//! 这里的类型都按原生会话 schema 冻结的精确形状序列化，所以在本 crate 里能
//! JSON 往返的值，在会话日志里也能往返。
//!
//! 不负责：日志读写、provider 协议、任何 tokio/reqwest 依赖。

pub mod error;
pub mod ids;
pub mod message;
pub mod time;

pub use error::{CoreError, Result};
pub use ids::{CallId, MessageId, RunId, SessionId, StepId, TraceId, TurnId};
pub use message::{MediaType, Message, MessageSource, Part, Role};
pub use time::now_ms;
