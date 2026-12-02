//! The window as an approval authority.
//!
//! A tool that wants confirmation emits `approval-requested` to the window and
//! parks a oneshot sender here. The `approval_decide` command resolves it. No
//! answer, a closed window, or a timeout all mean "unavailable", which the
//! runner treats as a refusal: the desktop never silently allows a call.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use drust_agent::{ApprovalRequest, Approver};
use drust_session::ApprovalOutcome;
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;

/// How long a tool waits for the window to answer.
///
/// Mirrors `drust_headless::APPROVAL_TIMEOUT` (crates/drust-headless/src/config.rs:38);
/// that constant is not re-exported, and the crates are not ours to change, so
/// the same value is restated here. The runner applies its own deadline too.
const TIMEOUT: Duration = Duration::from_secs(300);

/// Payload the window receives.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequested {
    /// Stable id the window echoes back with `approval_decide`.
    pub approval_id: String,
    /// Tool asking for permission.
    pub tool_name: String,
    /// Arguments, as the model wrote them (usually a JSON object string).
    pub arguments: String,
    /// Why the tool wants confirmation, when the tool says.
    pub reason: Option<String>,
}

/// Keeps the pending confirmations and the handle used to ask the window.
pub struct TauriApprover {
    app: AppHandle,
    pending: Mutex<HashMap<String, oneshot::Sender<bool>>>,
}

impl TauriApprover {
    /// Build an approver bound to one window.
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// Resolve one pending request. Returns whether the id was waiting.
    pub fn resolve(&self, approval_id: &str, allowed: bool) -> bool {
        let sender = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(approval_id));
        match sender {
            Some(sender) => sender.send(allowed).is_ok(),
            None => false,
        }
    }
}

#[async_trait::async_trait]
impl Approver for TauriApprover {
    async fn decide(&self, request: &ApprovalRequest) -> ApprovalOutcome {
        let approval_id = request.approval_id.clone();
        let payload = ApprovalRequested {
            approval_id: approval_id.clone(),
            tool_name: request.tool.clone(),
            arguments: request.arguments.clone(),
            reason: request.reason.clone(),
        };
        let (tx, rx) = oneshot::channel();
        {
            let Ok(mut pending) = self.pending.lock() else {
                return ApprovalOutcome::Unavailable;
            };
            pending.insert(approval_id.clone(), tx);
        }
        if self.app.emit("approval-requested", payload).is_err() {
            // No window to ask: drop the slot so a stray id cannot leak.
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&approval_id);
            }
            return ApprovalOutcome::Unavailable;
        }
        let outcome = match tokio::time::timeout(TIMEOUT, rx).await {
            Ok(Ok(true)) => ApprovalOutcome::Allowed,
            Ok(Ok(false)) => ApprovalOutcome::Rejected,
            // The sender was dropped (window gone) or the wait timed out.
            Ok(Err(_)) | Err(_) => ApprovalOutcome::Unavailable,
        };
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&approval_id);
        }
        outcome
    }
}
