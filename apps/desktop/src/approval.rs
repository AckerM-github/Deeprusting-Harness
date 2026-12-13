//! 把窗口作为审批权威。
//!
//! 需要确认的工具向窗口发 `approval-requested`，并在这里挂起一个 oneshot 发送端；
//! `approval_decide` 命令负责放行。没人回答、窗口已关或等待超时都表示“不可用”，
//! runner 将其视为拒绝：桌面端绝不静默放行调用。
//!
//! 多会话窗口里同一个工具可能在几个会话中同时请求确认，所以待办表按
//! `(session, approval_id)` 双键登记，窗口回答时必须带上会话 id。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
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
    /// 发起请求的会话；窗口回答时原样回传。
    pub session_id: String,
    /// 会话标题（可能还没有），给对话框做上下文。
    pub session_title: Option<String>,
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
    pending: Mutex<HashMap<(String, String), oneshot::Sender<bool>>>,
}

impl TauriApprover {
    /// 构造绑定到某个窗口的审批器。
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// 结束某个会话里的一个待处理请求，返回该 id 是否仍在等待。
    pub fn resolve(&self, session: &str, approval_id: &str, allowed: bool) -> bool {
        let key = (session.to_string(), approval_id.to_string());
        let sender = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(&key));
        match sender {
            Some(sender) => sender.send(allowed).is_ok(),
            None => false,
        }
    }

    /// 带上会话上下文向窗口询问一次授权。
    ///
    /// `session` 是日志里的真实会话 id（草稿会话在提交时还不存在，由调用方补上）；
    /// `title` 只用于展示，缺失时窗口退化成短 id。
    pub async fn decide_for(
        &self,
        session: &str,
        title: Option<&str>,
        request: &ApprovalRequest,
    ) -> ApprovalOutcome {
        let approval_id = request.approval_id.clone();
        let payload = ApprovalRequested {
            session_id: session.to_string(),
            session_title: title.map(ToString::to_string),
            approval_id: approval_id.clone(),
            tool_name: request.tool.clone(),
            arguments: request.arguments.clone(),
            reason: request.reason.clone(),
        };
        let (tx, rx) = oneshot::channel();
        let key = (session.to_string(), approval_id.clone());
        {
            let Ok(mut pending) = self.pending.lock() else {
                return ApprovalOutcome::Unavailable;
            };
            pending.insert(key.clone(), tx);
        }
        if self.app.emit("approval-requested", payload).is_err() {
            // 没有窗口可问：移除槽位，避免残留 id 泄漏。
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&key);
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
            pending.remove(&key);
        }
        outcome
    }
}

/// 绑定到某个会话的审批器：把会话 id 与标题带进每一次询问。
///
/// 每个 turn 的配置快照里放一个，因此会话被删除或切换时不会把决定送回别的会话。
pub struct SessionApprover {
    inner: Arc<TauriApprover>,
    session_id: String,
    session_title: Option<String>,
}

impl SessionApprover {
    /// 为一个会话构造审批器。
    pub fn new(
        inner: Arc<TauriApprover>,
        session_id: impl Into<String>,
        title: Option<String>,
    ) -> Self {
        Self {
            inner,
            session_id: session_id.into(),
            session_title: title,
        }
    }
}

#[async_trait::async_trait]
impl Approver for SessionApprover {
    async fn decide(&self, request: &ApprovalRequest) -> ApprovalOutcome {
        self.inner
            .decide_for(&self.session_id, self.session_title.as_deref(), request)
            .await
    }
}

#[async_trait::async_trait]
impl Approver for TauriApprover {
    async fn decide(&self, request: &ApprovalRequest) -> ApprovalOutcome {
        // 没有会话上下文的调用方（命令行式的单元测试）用一个空 id 登记即可。
        self.decide_for("", None, request).await
    }
}
