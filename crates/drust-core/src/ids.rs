//! 带类型的标识符。
//!
//! 会话 schema 里每种 ID 都有自己的 newtype，`CallId` 因此不可能被误传到需要
//! `MessageId` 的位置，解析函数也成为唯一的校验入口；serde 线上形式仍是普通字符串。
//!
//! 不负责：判定某个 ID 是否真的存在于日志里（那是 reader/fold 的事）。

use std::fmt;

use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::Digest;

use crate::error::{CoreError, Result};

/// 生成 16 位小写十六进制字符，取自一个新 v4 uuid 的前 8 字节。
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
    // 错误里回显 ID 时截断：一条恶意/错误的超长输入不该把日志和错误信息撑爆。
    const MAX: usize = 96;
    if value.len() <= MAX {
        value.to_string()
    } else {
        format!("{}...", &value[..MAX])
    }
}

/// 校验“前缀 + 恰好 16 位小写十六进制”的 ID 形状。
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

/// 校验 `session-` 前缀 + 小写带连字符的 36 字符 uuid4。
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

// 为每种 ID newtype 生成同一套线上表示：序列化为裸字符串、反序列化统一走
// parse，Display/Debug/FromStr/AsRef 也一并给出，保证所有 ID 的接线行为一致。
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

// 生成四个同构的十六进制 ID 类型（run/turn/step/call）：前缀不同，校验与
// 线上表示共用。新增 ID 家族时应直接复用本宏，而不是手写一份 impl。
macro_rules! hex_id {
    ($(#[$meta:meta])* $name:ident, $prefix:literal, $kind:literal) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        #[allow(clippy::new_without_default)]
        impl $name {
            /// 生成本类型的一个新 ID。
            ///
            /// 刻意不实现 `Default`：默认 ID 会是一个随机新值，那正是 ID 类型
            /// 不该有的隐式意外。
            pub fn new() -> Self {
                Self(format!("{}{}", $prefix, hex16()))
            }

            /// 从线上字符串形式解析并校验 ID。
            ///
            /// # Errors
            ///
            /// 前缀缺失或后缀不是 16 位小写十六进制时返回 [CoreError::InvalidId]。
            pub fn parse(raw: impl AsRef<str>) -> Result<Self> {
                let raw = raw.as_ref();
                check_prefixed_hex16(raw, $prefix).map_err(|reason| invalid($kind, raw, reason))?;
                Ok(Self(raw.to_string()))
            }

            /// 借用线上字符串形式。
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl_wire!($name);
    };
}

hex_id!(
    /// 标识会话内的一次 run（agent loop 的一次执行）。
    RunId,
    "run_",
    "run"
);
hex_id!(
    /// 标识一个 turn（一条用户提示词及其触发的全部工作）。
    TurnId,
    "turn_",
    "turn"
);
hex_id!(
    /// 标识一个 step（一次模型调用加上它请求的工具）。
    StepId,
    "step_",
    "step"
);
hex_id!(
    /// 标识一次工具调用，由 `tool.call`、`tool.result` 与请求它的 assistant
    /// `ToolCallPart` 共用。
    CallId,
    "call_",
    "call"
);

/// 标识一个原生会话；同时也是会话文件名的词干。
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(String);

#[allow(clippy::new_without_default)]
impl SessionId {
    /// 生成一个新的 `session-<uuid4>`。
    pub fn new() -> Self {
        Self(format!("session-{}", uuid::Uuid::new_v4()))
    }

    /// 解析并校验 session ID。
    ///
    /// # Errors
    ///
    /// 不是 `session-` 前缀的小写连字符 uuid4 时返回 [CoreError::InvalidId]。
    pub fn parse(raw: impl AsRef<str>) -> Result<Self> {
        let raw = raw.as_ref();
        check_session_like(raw).map_err(|reason| invalid("session", raw, reason))?;
        Ok(Self(raw.to_string()))
    }

    /// 借用线上字符串形式。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl_wire!(SessionId);

/// 标识会话内的一条消息。
///
/// 存在两种形状：记录消息用 `msg_<16hex>`；结果为从未落盘的调用而由 fold
/// 推导出的合成工具结果修复消息用 `msg_missing_<16hex>`。
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MessageId(String);

const MESSAGE_PREFIX: &str = "msg_";
const MESSAGE_MISSING_PREFIX: &str = "msg_missing_";

#[allow(clippy::new_without_default)]
impl MessageId {
    /// 生成一个新的记录消息 ID。
    pub fn new() -> Self {
        Self(format!("{}{}", MESSAGE_PREFIX, hex16()))
    }

    /// fold 为未配对的工具调用推导出的修复消息 ID。
    pub fn missing_for(call: &CallId) -> Self {
        // 修复 ID 是推导出来的而不是随机的：同一份日志 fold 两次必须得到同一个
        // 视图。把 call id 哈希成 8 字节即可。
        let digest = sha2::Sha256::digest(call.as_str().as_bytes());
        Self(format!(
            "{}{}",
            MESSAGE_MISSING_PREFIX,
            hex::encode(&digest[..8])
        ))
    }

    /// 解析并校验 message ID。
    ///
    /// # Errors
    ///
    /// 既不是 `msg_<16hex>` 也不是 `msg_missing_<16hex>` 时返回
    /// [CoreError::InvalidId]。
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

    /// 借用线上字符串形式。
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 是否为由 fold 推导出的修复消息。
    pub fn is_repair(&self) -> bool {
        self.0.starts_with(MESSAGE_MISSING_PREFIX)
    }
}

impl_wire!(MessageId);

/// W3C 形状的 trace ID：32 位小写十六进制，无前缀。
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TraceId(String);

#[allow(clippy::new_without_default)]
impl TraceId {
    /// 生成一个新的 trace ID。
    pub fn new() -> Self {
        let mut bytes = [0u8; 16];
        let uuid = uuid::Uuid::new_v4();
        bytes.copy_from_slice(uuid.as_bytes());
        Self(hex::encode(bytes))
    }

    /// 解析并校验 trace ID。
    ///
    /// # Errors
    ///
    /// 长度不是 32 或含非小写十六进制字符时返回 [CoreError::InvalidId]。
    pub fn parse(raw: impl AsRef<str>) -> Result<Self> {
        let raw = raw.as_ref();
        if raw.len() != 32 || !is_lower_hex(raw) {
            return Err(invalid("trace", raw, "expected 32 lowercase hex digits"));
        }
        Ok(Self(raw.to_string()))
    }

    /// 借用线上字符串形式。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl_wire!(TraceId);

#[cfg(test)]
mod tests {
    use super::*;

    // 生成器与解析器成对：new() 产出的每种 ID 都必须能被 parse 接受。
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

    // 各种坏形状（长度、大小写、版本位、前缀）都要被拒绝，好的边界形状要接受。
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

    // 修复 ID 必须只由 call id 决定，重复推导结果相同且被标记为修复。
    #[test]
    fn repair_ids_are_deterministic() {
        let call = CallId::parse("call_0123456789abcdef").unwrap();
        assert_eq!(MessageId::missing_for(&call), MessageId::missing_for(&call));
        assert!(MessageId::missing_for(&call).is_repair());
    }

    // 线上形式就是裸字符串：JSON 往返后形状与值都不变。
    #[test]
    fn json_round_trip_keeps_wire_shape() {
        let id = RunId::new();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, format!("\"{}\"", id.as_str()));
        let back: RunId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
    }
}
