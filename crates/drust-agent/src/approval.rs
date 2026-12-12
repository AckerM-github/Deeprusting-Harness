//! Approval policy: who, if anyone, must say yes before a tool call runs.
//!
//! The log owns the facts: an ask policy writes `approval.requested`, waits for
//! one decision, writes `approval.decided`, and records the decision in the next
//! checkpoint. The policy itself decides only whether a call needs a human and
//! which approver to ask; the loop in `runner` owns the event order.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use drust_core::CallId;
use drust_session::ApprovalOutcome;
use sha2::Digest;

/// One tool call waiting for a decision.
///
/// `arguments` is the raw JSON string the model produced, kept verbatim so an
/// approver sees exactly what would run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    /// Deterministic id derived from the call id.
    pub approval_id: String,
    /// Call that needs approval.
    pub call_id: CallId,
    /// Tool name.
    pub tool: String,
    /// Raw JSON arguments, exactly as the model emitted them.
    pub arguments: String,
    /// Why the loop is asking.
    pub reason: Option<String>,
}

/// Answers one approval request.
#[async_trait]
pub trait Approver: Send + Sync {
    /// Decide whether the request may run.
    async fn decide(&self, request: &ApprovalRequest) -> ApprovalOutcome;
}

/// What the loop does when a tool asks for approval.
#[derive(Clone, Default)]
pub enum ApprovalPolicy {
    /// Run the call without asking anyone.
    #[default]
    Allow,
    /// Never run the call; record a rejection.
    Deny,
    /// Ask the approver, optionally giving up after `timeout`.
    Ask {
        /// Who to ask.
        approver: Arc<dyn Approver>,
        /// How long to wait before the decision becomes `Unavailable`.
        timeout: Option<Duration>,
    },
}

/// Approves every request.
pub struct AllowAll;

#[async_trait]
impl Approver for AllowAll {
    async fn decide(&self, _request: &ApprovalRequest) -> ApprovalOutcome {
        ApprovalOutcome::Allowed
    }
}

/// Rejects every request.
pub struct DenyAll;

#[async_trait]
impl Approver for DenyAll {
    async fn decide(&self, _request: &ApprovalRequest) -> ApprovalOutcome {
        ApprovalOutcome::Rejected
    }
}

/// The deterministic approval id for one tool call.
///
/// Derived, not random, for the same reason `MessageId::missing_for` is: folding
/// or replaying the same log twice must produce the same ids, so a retried or
/// replayed call deduplicates against its own earlier approval.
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
