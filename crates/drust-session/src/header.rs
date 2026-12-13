//! 会话 header：每份日志的第一行，写定后不可变。
//!
//! header 决定这份日志能否被本版本读取（schema）、会话属于谁（id/cwd/preset）、
//! 以及它的来历（origin、parent、fork 点、委派深度）。校验失败意味着整份日志
//! 不可信，因此 [SessionHeader::validate] 宁可拒绝也不做兼容性猜测。

use serde::{Deserialize, Serialize};

use drust_core::SessionId;

use crate::error::{Result, SessionError};

/// 本 crate 写入并读取的 schema 版本。
pub const SCHEMA: u32 = 1;

/// 会话存在的原因（创建入口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// 由人类启动。
    User,
    /// 由 headless 入口启动。
    Headless,
    /// 作为 subagent 派生。
    Subagent,
    /// 从另一个会话 fork 而来。
    Fork,
    /// 由后台定时任务触发启动。
    Schedule,
}

/// 会话日志的第一行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHeader {
    /// 恒为 `"session"`；用它把第 1 行与后续事件区分开。
    #[serde(rename = "type")]
    pub tag: HeaderTag,
    /// schema 版本。
    pub schema: u32,
    /// 会话 ID，与文件名一致。
    pub id: SessionId,
    /// 创建时间，UTC epoch 毫秒。
    pub created_at: i64,
    /// 工作目录，必须是绝对路径。
    pub cwd: String,
    /// 创建该会话的 preset ID。
    pub preset: String,
    /// fork 与 subagent 的父会话；不存在时序列化为 null。
    ///
    /// 旧日志早于该字段，反序列化为 `None`。
    #[serde(default)]
    pub parent_id: Option<SessionId>,
    /// fork 切分点：在该事件序号（1-based）之后切出子会话；非 fork 日志没有该字段。
    ///
    /// 旧日志早于该字段，反序列化为 `None`；fork 日志上出现 `None` 表示当时
    /// 没有记录切分点。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_at: Option<u64>,
    /// 会话的创建来源。
    pub origin: Origin,
    /// 该会话在委派树中的深度。
    pub delegation_depth: u32,
}

/// header 判别字段。只有一个取值的闭集。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HeaderTag {
    /// 会话 header 标记。
    #[serde(rename = "session")]
    Session,
}

/// 判断 preset ID 是否合法：小写字母开头，最长 64，只含小写字母、数字与 `-`。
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
    /// 为全新会话构造 header（无父会话、深度 0）。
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

    /// 为子会话（fork 或 subagent）构造 header。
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

    /// 强制 header 的全部不变量。
    ///
    /// # Errors
    ///
    /// schema 不支持、时间戳为负、cwd 非绝对路径、preset 形状非法、subagent/fork
    /// 缺少 parent_id，或 subagent 的委派深度为 0 时返回 [SessionError::Header]。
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
    // 这里刻意不用 std 的 Path::is_absolute：需要同时接受 Unix 与 Windows 两种
    // 绝对路径形状，因为会话日志会在不同平台间被读取和分享。
    if path.is_empty() {
        return false;
    }
    let bytes = path.as_bytes();
    if bytes[0] == b'/' {
        return true;
    }
    // Windows 盘符形式：C:... 或 C:/...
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

    // header 的字段顺序即线上顺序，且缺失的 parent_id 必须显式写成 null。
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

    // cwd 必须是绝对路径，相对路径整份 header 作废。
    #[test]
    fn relative_cwd_is_rejected() {
        let mut header = header();
        header.cwd = "relative/dir".to_string();
        assert!(header.validate().is_err());
    }

    // preset 形状：小写、数字、短横；拒绝大写、前导短横、空串和其他字符。
    #[test]
    fn preset_shape_is_enforced() {
        assert!(valid_preset("standard"));
        assert!(valid_preset("ptc-2"));
        assert!(!valid_preset("Standard"));
        assert!(!valid_preset("-lead"));
        assert!(!valid_preset(""));
        assert!(!valid_preset("a-b_c"));
    }

    // subagent 必须有父会话且深度至少为 1，否则无法还原委派树。
    #[test]
    fn subagent_requires_parent_and_depth() {
        let id = SessionId::new();
        let mut header = SessionHeader::new(id, 1, "D:\\x", "standard", Origin::Subagent);
        assert!(header.validate().is_err());
        header.parent_id = Some(SessionId::new());
        header.delegation_depth = 1;
        header.validate().unwrap();
    }

    // header 是闭集（deny_unknown_fields）：多出的字段说明写入方与读取方版本不一致。
    #[test]
    fn unknown_header_field_is_rejected() {
        let json = r#"{"type":"session","schema":1,"id":"session-01234567-89ab-4cde-8f01-234567890abc","created_at":0,"cwd":"D:\x","preset":"standard","parent_id":null,"origin":"user","delegation_depth":0,"title":"nope"}"#;
        assert!(serde_json::from_str::<SessionHeader>(json).is_err());
    }
}
