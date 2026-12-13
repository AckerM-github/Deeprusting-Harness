//! 把窗口作为审批权威。
//!
//! 需要确认的工具向窗口发 `approval-requested`，并在这里挂起一个 oneshot 发送端；
//! `approval_decide` 命令负责放行。没人回答、窗口已关或等待超时都表示“不可用”，
//! runner 将其视为拒绝：桌面端绝不静默放行调用。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use drust_agent::{ApprovalRequest, Approver};
use drust_session::ApprovalOutcome;
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;

/// 工具等待窗口回答的最长时间。
///
/// 与 `drust_headless::APPROVAL_TIMEOUT`（crates/drust-headless/src/config.rs:38）保持一致；
/// 那个常量没有重新导出，而这些 crate 不归本工程改，所以这里复述同一个值。
/// runner 自己还会再套一层截止时间。
const TIMEOUT: Duration = Duration::from_secs(300);

/// 窗口收到的审批负载。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequested {
    /// id 稳定不变，窗口用它在 `approval_decide` 中回传决定。
    pub approval_id: String,
    /// 请求授权的工具名。
    pub tool_name: String,
    /// 工具参数，保持模型写下的原样（通常是 JSON 对象字符串）。
    pub arguments: String,
    /// 工具说明的申请理由（若工具给了）。
    pub reason: Option<String>,
}

/// 保存待处理的确认请求，以及用来询问窗口的句柄。
pub struct TauriApprover {
    app: AppHandle,
    pending: Mutex<HashMap<String, oneshot::Sender<bool>>>,
}

impl TauriApprover {
    /// 构造绑定到某个窗口的审批器。
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// 结束一个待处理请求，返回该 id 是否仍在等待。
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
            // 没有窗口可问：移除槽位，避免残留 id 泄漏。
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&approval_id);
            }
            return ApprovalOutcome::Unavailable;
        }
        let outcome = match tokio::time::timeout(TIMEOUT, rx).await {
            Ok(Ok(true)) => ApprovalOutcome::Allowed,
            Ok(Ok(false)) => ApprovalOutcome::Rejected,
            // 发送端被丢弃（窗口没了），或等待超时。
            Ok(Err(_)) | Err(_) => ApprovalOutcome::Unavailable,
        };
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&approval_id);
        }
        outcome
    }
}
