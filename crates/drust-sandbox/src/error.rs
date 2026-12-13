//! 沙箱错误类型：所有沙箱操作失败的统一表示。
//!
//! 每个变体都是 fail-closed 语义的载体：实现宁可返回这里的错误，也不在没有请求的
//! 隔离下执行。错误可序列化，便于跨进程边界或写进日志转发。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::PathAccess;

/// 沙箱操作可能失败的所有方式。
///
/// 这些变体都是 fail-closed：实现返回其中之一，而不是在没有请求的隔离时执行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum SandboxError {
    /// 该路径在沙箱策略下不可访问。
    #[error("sandbox denied {access:?} access to {path}: {reason}")]
    Denied {
        /// 被拒绝的路径，与交给沙箱时的形式一致。
        path: PathBuf,
        /// 请求的访问类型。
        access: PathAccess,
        /// 人能读懂的策略原因。
        reason: String,
    },
    /// 子进程无法创建。
    #[error("sandbox failed to start process: {message}")]
    Spawn {
        /// 创建失败的细节。
        message: String,
    },
    /// 命令超时无法被强制执行。
    #[error("sandbox command timed out after {0} ms and could not be terminated")]
    Timeout(u64),
    /// 请求的组合在当前平台或构建上不受支持。
    #[error("sandbox operation is unsupported: {0}")]
    Unsupported(String),
    /// 操作系统或文件系统操作失败。
    #[error("sandbox I/O error: {0}")]
    Io(String),
}

impl SandboxError {
    /// 构造 [`SandboxError::Denied`]。
    pub fn denied(path: impl Into<PathBuf>, access: PathAccess, reason: impl Into<String>) -> Self {
        Self::Denied {
            path: path.into(),
            access,
            reason: reason.into(),
        }
    }

    /// 构造 [`SandboxError::Spawn`]。
    pub fn spawn(message: impl Into<String>) -> Self {
        Self::Spawn {
            message: message.into(),
        }
    }

    /// 构造 [`SandboxError::Io`]。
    pub fn io(message: impl Into<String>) -> Self {
        Self::Io(message.into())
    }
}

impl From<std::io::Error> for SandboxError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    // 拒绝错误必须把路径、访问类型和原因都带进 Display 文本。
    #[test]
    fn denied_displays_path_and_access() {
        let error = SandboxError::denied(Path::new("C:\\secret"), PathAccess::Write, "read-only");
        let text = error.to_string();
        assert!(text.contains("C:\\secret"), "{text}");
        assert!(text.contains("Write"), "{text}");
        assert!(text.contains("read-only"), "{text}");
    }

    // 五个变体都要能 JSON 往返，这是跨 crate 的既有契约。
    #[test]
    fn errors_round_trip_through_json() {
        let cases = [
            SandboxError::denied("x", PathAccess::Read, "nope"),
            SandboxError::spawn("no exe"),
            SandboxError::Timeout(300),
            SandboxError::Unsupported("posix only".to_string()),
            SandboxError::io("disk on fire"),
        ];
        for case in cases {
            let json = serde_json::to_string(&case).expect("serialize");
            let back: SandboxError = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(case, back);
        }
    }
}
