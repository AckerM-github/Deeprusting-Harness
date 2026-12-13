//! 审批策略：一次工具调用执行前，是否、由谁必须点头。
//!
//! 事实归日志所有：ask 策略先写 `approval.requested`，等一个决定，再写
//! `approval.decided`，并把这个决定记进下一次 checkpoint。策略本身只决定
//! 这次调用要不要问人、问哪个 approver；事件顺序由 `runner` 里的循环拥有。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use drust_core::CallId;
use drust_session::ApprovalOutcome;
use sha2::Digest;

/// 一次等待决定的工具调用。
///
/// `arguments` 是模型产出的原始 JSON 字符串，逐字保留，好让 approver 看到的
/// 正是将要执行的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// 由 call id 推导出的确定性 id。
    pub approval_id: String,
    /// 需要审批的调用 id。
    pub call_id: CallId,
    /// 工具名。
    pub tool: String,
    /// 模型产出的原始 JSON 参数，逐字保留。
    pub arguments: String,
    /// 循环发起这次询问的原因（当前实现传 `None`）。
    pub reason: Option<String>,
}

/// 回答一次审批请求。
#[async_trait]
pub trait Approver: Send + Sync {
    /// 决定这个请求能否执行。
    async fn decide(&self, request: &ApprovalRequest) -> ApprovalOutcome;
}

/// 工具请求审批时循环怎么做。
#[derive(Clone, Default)]
pub enum ApprovalPolicy {
    /// 不询问任何人，直接执行。
    #[default]
    Allow,
    /// 永不执行；记录一次拒绝。
    Deny,
    /// 询问 approver，可选的 `timeout` 到点后放弃。
    Ask {
        /// 询问谁。
        approver: Arc<dyn Approver>,
        /// 等待决定的上限；超时后决定记为 `Unavailable`。
        timeout: Option<Duration>,
    },
}

/// 批准所有请求。
pub struct AllowAll;

#[async_trait]
impl Approver for AllowAll {
    async fn decide(&self, _request: &ApprovalRequest) -> ApprovalOutcome {
        ApprovalOutcome::Allowed
    }
}

/// 拒绝所有请求。
pub struct DenyAll;

#[async_trait]
impl Approver for DenyAll {
    async fn decide(&self, _request: &ApprovalRequest) -> ApprovalOutcome {
        ApprovalOutcome::Rejected
    }
}

/// 一次工具调用的确定性审批 id。
///
/// 与 `MessageId::missing_for` 同理，id 是推导出来的而不是随机的：同一份日志
/// 折叠或重放两次必须得到相同的 id，这样重试或重放的调用能对照它自己先前的
/// 审批去重。
pub fn approval_id_for(call: &CallId) -> String {
    let digest = sha2::Sha256::digest(call.as_str().as_bytes());
    format!("apv_{}", hex::encode(&digest[..8]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_id_is_deterministic_and_well_formed() {
        let call = CallId::new();
        let first = approval_id_for(&call);
        assert_eq!(first, approval_id_for(&call));
        assert_eq!(first.len(), "apv_".len() + 16);
        let hex = first.strip_prefix("apv_").expect("prefix");
        assert!(
            hex.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "expected 16 lowercase hex digits, got {hex}"
        );
    }
}
