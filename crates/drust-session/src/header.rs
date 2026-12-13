//! The session header: the first line of every log, immutable once written.

use serde::{Deserialize, Serialize};

use drust_core::SessionId;

use crate::error::{Result, SessionError};

/// Schema version this crate writes and reads.
pub const SCHEMA: u32 = 1;

/// Why the session exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// Started by a human.
    User,
    /// Started by the headless entry point.
    Headless,
    /// Spawned as a subagent.
    Subagent,
    /// Forked from another session.
    Fork,
    /// Started by a schedule firing in the background.
    Schedule,
}

/// First line of a session log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHeader {
    /// Always `"session"`; the discriminator that separates line 1 from events.
    #[serde(rename = "type")]
    pub tag: HeaderTag,
    /// Schema version.
    pub schema: u32,
    /// Session id, matches the file name.
    pub id: SessionId,
    /// Creation time, UTC epoch milliseconds.
    pub created_at: i64,
    /// Working directory, absolute.
    pub cwd: String,
    /// Preset id that created the session.
    pub preset: String,
    /// Parent session for forks and subagents; serialized as null when absent.
    ///
    /// Old logs predate the field and deserialize as `None`.
    #[serde(default)]
    pub parent_id: Option<SessionId>,
    /// Event index (1-based) a fork was cut after; absent on non-forked logs.
    ///
    /// Old logs predate this field and deserialize as `None`; `None` on a
    /// forked header means the fork point was not recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_at: Option<u64>,
    /// Why the session exists.
    pub origin: Origin,
    /// How deep in a delegation tree this session sits.
    pub delegation_depth: u32,
}

/// The header discriminator. A closed set of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HeaderTag {
    /// Session header marker.
    #[serde(rename = "session")]
    Session,
}

/// Result of preset-id validation.
pub fn valid_preset(id: &str) -> bool {
    let bytes = id.as_bytes();
    match bytes.first() {
        Some(b) if b.is_ascii_lowercase() => {}
        _ => return false,
    }
    if bytes.len() > 64 {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

impl SessionHeader {
    /// Build a header for a brand-new session.
    pub fn new(
        id: SessionId,
        created_at: i64,
        cwd: impl Into<String>,
        preset: impl Into<String>,
        origin: Origin,
    ) -> Self {
        Self {
            tag: HeaderTag::Session,
            schema: SCHEMA,
            id,
            created_at,
            cwd: cwd.into(),
            preset: preset.into(),
            parent_id: None,
            fork_at: None,
            origin,
            delegation_depth: 0,
        }
    }

    /// Build a header for a child session (fork or subagent).
    pub fn child(
        id: SessionId,
        created_at: i64,
        cwd: impl Into<String>,
        preset: impl Into<String>,
        parent: SessionId,
        origin: Origin,
        delegation_depth: u32,
    ) -> Self {
        Self {
            parent_id: Some(parent),
            delegation_depth,
            ..Self::new(id, created_at, cwd, preset, origin)
        }
    }

    /// Enforce the header invariants.
    pub fn validate(&self) -> Result<()> {
        if self.schema != SCHEMA {
            return Err(SessionError::Header(format!(
                "unsupported schema {}, this build reads {SCHEMA}",
                self.schema
            )));
        }
        if self.created_at < 0 {
            return Err(SessionError::Header("created_at must be >= 0".to_string()));
        }
        if !is_absolute_path(&self.cwd) {
            return Err(SessionError::Header(format!(
                "cwd must be absolute, got {:?}",
                self.cwd
            )));
        }
        if !valid_preset(&self.preset) {
            return Err(SessionError::Header(format!(
                "preset {:?} is not a lowercase short-dash id",
                self.preset
            )));
        }
        if matches!(self.origin, Origin::Subagent | Origin::Fork) && self.parent_id.is_none() {
            return Err(SessionError::Header(
                "subagent and fork sessions require parent_id".to_string(),
            ));
        }
        if matches!(self.origin, Origin::Subagent) && self.delegation_depth == 0 {
            return Err(SessionError::Header(
                "subagent sessions require delegation_depth >= 1".to_string(),
            ));
        }
        Ok(())
    }
}

fn is_absolute_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let bytes = path.as_bytes();
    if bytes[0] == b'/' {
        return true;
    }
    // Windows drive letter: C:... or C:/...
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return bytes[2] == b'\\' || bytes[2] == b'/';
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> SessionHeader {
        let id = SessionId::new();
        SessionHeader::new(id, 1_700_000_000_000, "D:\\Code", "standard", Origin::User)
    }

    #[test]
    fn header_round_trips_in_wire_order() {
        let mut header = header();
        header.parent_id = None;
        header.validate().unwrap();
        let json = serde_json::to_string(&header).unwrap();
        assert!(
            json.starts_with(r#"{"type":"session","schema":1,"#),
            "{json}"
        );
        assert!(json.contains(r#""parent_id":null"#), "{json}");
        let back: SessionHeader = serde_json::from_str(&json).unwrap();
        assert_eq!(back, header);
    }

    #[test]
    fn relative_cwd_is_rejected() {
        let mut header = header();
        header.cwd = "relative/dir".to_string();
        assert!(header.validate().is_err());
    }

    #[test]
    fn preset_shape_is_enforced() {
        assert!(valid_preset("standard"));
        assert!(valid_preset("ptc-2"));
        assert!(!valid_preset("Standard"));
        assert!(!valid_preset("-lead"));
        assert!(!valid_preset(""));
        assert!(!valid_preset("a-b_c"));
    }

    #[test]
    fn subagent_requires_parent_and_depth() {
        let id = SessionId::new();
        let mut header = SessionHeader::new(id, 1, "D:\\x", "standard", Origin::Subagent);
        assert!(header.validate().is_err());
        header.parent_id = Some(SessionId::new());
        header.delegation_depth = 1;
        header.validate().unwrap();
    }

    #[test]
    fn unknown_header_field_is_rejected() {
        let json = r#"{"type":"session","schema":1,"id":"session-01234567-89ab-4cde-8f01-234567890abc","created_at":0,"cwd":"D:\x","preset":"standard","parent_id":null,"origin":"user","delegation_depth":0,"title":"nope"}"#;
        assert!(serde_json::from_str::<SessionHeader>(json).is_err());
    }
}
