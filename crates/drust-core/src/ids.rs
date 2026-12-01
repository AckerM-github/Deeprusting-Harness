//! Typed identifiers.
//!
//! Every id kind in the session schema has its own newtype so that a `CallId`
//! can never be passed where a `MessageId` is expected, and so that parsing is
//! the single validation point. `serde` keeps the wire form a plain string.

use std::fmt;

use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::Digest;

use crate::error::{CoreError, Result};

/// 16 lowercase hex digits, freshly generated from a v4 uuid.
fn hex16() -> String {
    let uuid = uuid::Uuid::new_v4();
    hex::encode(&uuid.as_bytes()[..8])
}

fn invalid(kind: &'static str, value: &str, reason: &'static str) -> CoreError {
    CoreError::InvalidId {
        kind,
        value: truncate(value),
        reason,
    }
}

fn truncate(value: &str) -> String {
    const MAX: usize = 96;
    if value.len() <= MAX {
        value.to_string()
    } else {
        format!("{}...", &value[..MAX])
    }
}

/// `prefix` followed by exactly 16 lowercase hex digits.
fn check_prefixed_hex16(value: &str, prefix: &str) -> std::result::Result<(), &'static str> {
    let rest = value
        .strip_prefix(prefix)
        .ok_or("missing required prefix")?;
    if rest.len() != 16 || !is_lower_hex(rest) {
        return Err("expected 16 lowercase hex digits after the prefix");
    }
    Ok(())
}

fn is_lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `session-` followed by a lowercase hyphenated uuid.
fn check_session_like(value: &str) -> std::result::Result<(), &'static str> {
    let rest = value
        .strip_prefix("session-")
        .ok_or("missing required prefix")?;
    let bytes = rest.as_bytes();
    if bytes.len() != 36 {
        return Err("expected a hyphenated 36 character uuid");
    }
    for (index, byte) in bytes.iter().enumerate() {
        let is_dash_slot = matches!(index, 8 | 13 | 18 | 23);
        if is_dash_slot {
            if *byte != b'-' {
                return Err("expected '-' at uuid group boundary");
            }
        } else if !matches!(*byte, b'0'..=b'9' | b'a'..=b'f') {
            return Err("expected lowercase hex digits in uuid");
        }
    }
    if bytes[14] != b'4' {
        return Err("expected a version 4 uuid");
    }
    Ok(())
}

macro_rules! impl_wire {
    ($name:ident) => {
        impl Serialize for $name {
            fn serialize<S: Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                let raw = String::deserialize(deserializer)?;
                Self::parse(&raw).map_err(de::Error::custom)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.0)
            }
        }

        impl std::str::FromStr for $name {
            type Err = CoreError;
            fn from_str(raw: &str) -> Result<Self> {
                Self::parse(raw)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

macro_rules! hex_id {
    ($(#[$meta:meta])* $name:ident, $prefix:literal, $kind:literal) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        #[allow(clippy::new_without_default)]
        impl $name {
            /// Generate a fresh id of this kind.
            ///
            /// Deliberately not `Default`: a default id would be a fresh random
            /// value, which is exactly the kind of implicit surprise an id type
            /// should not have.
            pub fn new() -> Self {
                Self(format!("{}{}", $prefix, hex16()))
            }

            /// Parse and validate an id from its wire form.
            pub fn parse(raw: impl AsRef<str>) -> Result<Self> {
                let raw = raw.as_ref();
                check_prefixed_hex16(raw, $prefix).map_err(|reason| invalid($kind, raw, reason))?;
                Ok(Self(raw.to_string()))
            }

            /// Borrow the wire form.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl_wire!($name);
    };
}

hex_id!(
    /// Identifies one run (one execution of the agent loop) inside a session.
    RunId,
    "run_",
    "run"
);
hex_id!(
    /// Identifies one turn (one user prompt and everything it drove).
    TurnId,
    "turn_",
    "turn"
);
hex_id!(
    /// Identifies one step (one model call plus the tools it requested).
    StepId,
    "step_",
    "step"
);
hex_id!(
    /// Identifies one tool call, shared by `tool.call`, `tool.result` and the
    /// assistant `ToolCallPart` that requested it.
    CallId,
    "call_",
    "call"
);

/// Identifies a native session; also the session file's filename stem.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(String);

#[allow(clippy::new_without_default)]
impl SessionId {
    /// Generate a fresh `session-<uuid4>`.
    pub fn new() -> Self {
        Self(format!("session-{}", uuid::Uuid::new_v4()))
    }

    /// Parse and validate a session id.
    pub fn parse(raw: impl AsRef<str>) -> Result<Self> {
        let raw = raw.as_ref();
        check_session_like(raw).map_err(|reason| invalid("session", raw, reason))?;
        Ok(Self(raw.to_string()))
    }

    /// Borrow the wire form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl_wire!(SessionId);

/// Identifies a message inside a session.
///
/// Two shapes exist: `msg_<16hex>` for recorded messages and
/// `msg_missing_<16hex>` for the synthetic tool-result repairs the fold
/// derives for calls whose result was never recorded.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MessageId(String);

const MESSAGE_PREFIX: &str = "msg_";
const MESSAGE_MISSING_PREFIX: &str = "msg_missing_";

#[allow(clippy::new_without_default)]
impl MessageId {
    /// Generate a fresh recorded message id.
    pub fn new() -> Self {
        Self(format!("{}{}", MESSAGE_PREFIX, hex16()))
    }

    /// The repair id the fold derives for an unpaired tool call.
    pub fn missing_for(call: &CallId) -> Self {
        // The repair id is derived, not random: folding the same log twice must
        // produce the same view. Hash the call id into 8 bytes.
        let digest = sha2::Sha256::digest(call.as_str().as_bytes());
        Self(format!(
            "{}{}",
            MESSAGE_MISSING_PREFIX,
            hex::encode(&digest[..8])
        ))
    }

    /// Parse and validate a message id.
    pub fn parse(raw: impl AsRef<str>) -> Result<Self> {
        let raw = raw.as_ref();
        if raw.starts_with(MESSAGE_MISSING_PREFIX) {
            check_prefixed_hex16(raw, MESSAGE_MISSING_PREFIX)
                .map_err(|reason| invalid("message", raw, reason))?;
        } else {
            check_prefixed_hex16(raw, MESSAGE_PREFIX)
                .map_err(|reason| invalid("message", raw, reason))?;
        }
        Ok(Self(raw.to_string()))
    }

    /// Borrow the wire form.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// True when this is a fold-derived repair message.
    pub fn is_repair(&self) -> bool {
        self.0.starts_with(MESSAGE_MISSING_PREFIX)
    }
}

impl_wire!(MessageId);

/// W3C-shaped trace id: 32 lowercase hex digits, no prefix.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TraceId(String);

#[allow(clippy::new_without_default)]
impl TraceId {
    /// Generate a fresh trace id.
    pub fn new() -> Self {
        let mut bytes = [0u8; 16];
        let uuid = uuid::Uuid::new_v4();
        bytes.copy_from_slice(uuid.as_bytes());
        Self(hex::encode(bytes))
    }

    /// Parse and validate a trace id.
    pub fn parse(raw: impl AsRef<str>) -> Result<Self> {
        let raw = raw.as_ref();
        if raw.len() != 32 || !is_lower_hex(raw) {
            return Err(invalid("trace", raw, "expected 32 lowercase hex digits"));
        }
        Ok(Self(raw.to_string()))
    }

    /// Borrow the wire form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl_wire!(TraceId);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_ids_parse_back() {
        assert!(SessionId::parse(SessionId::new().as_str()).is_ok());
        assert!(RunId::parse(RunId::new().as_str()).is_ok());
        assert!(TurnId::parse(TurnId::new().as_str()).is_ok());
        assert!(StepId::parse(StepId::new().as_str()).is_ok());
        assert!(CallId::parse(CallId::new().as_str()).is_ok());
        assert!(MessageId::parse(MessageId::new().as_str()).is_ok());
        assert!(TraceId::parse(TraceId::new().as_str()).is_ok());
    }

    #[test]
    fn rejects_bad_shapes() {
        assert!(RunId::parse("run_XYZ").is_err());
        assert!(RunId::parse("run_0123456789abcdef").is_ok());
        assert!(RunId::parse("run_0123456789abcdef0").is_err());
        assert!(MessageId::parse("msg_0123456789abcdef").is_ok());
        assert!(MessageId::parse("msg_missing_0123456789abcdef").is_ok());
        assert!(MessageId::parse("msg_missing_zz23456789abcdef").is_err());
        assert!(TraceId::parse("a".repeat(31)).is_err());
        assert!(TraceId::parse("A".repeat(32)).is_err());
        assert!(SessionId::parse("session-7f3a9c1e-2b4d-4e6f-8a90-1c2d3e4f5a6b").is_ok());
        assert!(SessionId::parse("session-7f3a9c1e-2b4d-3e6f-8a90-1c2d3e4f5a6b").is_err());
    }

    #[test]
    fn repair_ids_are_deterministic() {
        let call = CallId::parse("call_0123456789abcdef").unwrap();
        assert_eq!(MessageId::missing_for(&call), MessageId::missing_for(&call));
        assert!(MessageId::missing_for(&call).is_repair());
    }

    #[test]
    fn json_round_trip_keeps_wire_shape() {
        let id = RunId::new();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, format!("\"{}\"", id.as_str()));
        let back: RunId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
    }
}
