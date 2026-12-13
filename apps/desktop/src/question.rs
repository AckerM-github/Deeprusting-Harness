//! 窗口作为 `ask_user_question` 的回答者。
//!
//! agent 循环自己拦下这个工具：先把问题写进会话日志，再通过这里把
//! `question-asked` 发给窗口并挂起一个 oneshot；`question_answer` 命令负责放行。
//! 没有窗口、窗口关闭或 300 秒内没人回答，都不会假装有答案。
//!
//! 与审批一样，待回答表按 `(session, question_id)` 双键登记：多个会话可以同时提问。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use drust_agent::{QuestionAnswer, QuestionAsker, QuestionRequest};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;

/// 窗口最多有多少时间回答一个问题。
///
/// 与 approval.rs 的确认超时保持一致：同一个窗口、同一套“没人回答就放弃”的语义。
const TIMEOUT: Duration = Duration::from_secs(300);

/// 窗口回传的回答。
#[derive(Debug, Clone)]
pub enum Reply {
    /// 用户选择了选项或输入了文本。
    Answered(String),
    /// 用户跳过了这个问题。
    Dismissed,
}

/// 窗口收到的问题负载。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionAsked {
    /// 发起提问的会话；窗口回答时原样回传。
    pub session_id: String,
    /// 会话标题（可能还没有）。
    pub session_title: Option<String>,
    /// 窗口用这个 id 回传回答。
    pub question_id: String,
    /// 问题正文。
    pub question: String,
    /// 建议选项；空表示只能自由输入。
    pub options: Vec<String>,
    /// 是否允许自由输入。
    pub allow_custom: bool,
    /// 触发这次提问的工具调用；当前日志里的事件已经带了它。
    pub tool_call_id: Option<String>,
}

/// 保存待回答的问题和向窗口发事件的句柄。
pub struct TauriAsker {
    app: AppHandle,
    pending: Mutex<HashMap<(String, String), oneshot::Sender<Reply>>>,
}

impl TauriAsker {
    /// 绑定一个窗口。
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// 回答某个会话里的一个待处理问题。返回该 id 是否还在等待。
    pub fn resolve(&self, session: &str, question_id: &str, reply: Reply) -> bool {
        let key = (session.to_string(), question_id.to_string());
        let sender = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(&key));
        match sender {
            Some(sender) => sender.send(reply).is_ok(),
            None => false,
        }
    }

    /// 带上会话上下文向窗口提问一次。
    pub async fn ask_for(
        &self,
        session: &str,
        title: Option<&str>,
        request: &QuestionRequest,
    ) -> QuestionAnswer {
        let question_id = request.question_id.clone();
        let payload = QuestionAsked {
            session_id: session.to_string(),
            session_title: title.map(ToString::to_string),
            question_id: question_id.clone(),
            question: request.question.clone(),
            options: request.options.clone(),
            allow_custom: request.allow_custom,
            tool_call_id: None,
        };
        let (tx, rx) = oneshot::channel();
        let key = (session.to_string(), question_id.clone());
        {
            let Ok(mut pending) = self.pending.lock() else {
                return QuestionAnswer::Unavailable;
            };
            pending.insert(key.clone(), tx);
        }
        if self.app.emit("question-asked", payload).is_err() {
            // 没有窗口可问：移除槽位，避免残留 id 泄漏。
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&key);
            }
            return QuestionAnswer::Unavailable;
        }
        let answer = match tokio::time::timeout(TIMEOUT, rx).await {
            Ok(Ok(Reply::Answered(text))) => QuestionAnswer::Answered(text),
            Ok(Ok(Reply::Dismissed)) => QuestionAnswer::Dismissed,
            // 发送端被丢弃（窗口没了）：没有可问的人。
            Ok(Err(_)) => QuestionAnswer::Unavailable,
            Err(_) => QuestionAnswer::TimedOut,
        };
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&key);
        }
        answer
    }
}

/// 绑定到某个会话的提问器：把会话 id 与标题带进每一次提问。
pub struct SessionAsker {
    inner: Arc<TauriAsker>,
    session_id: String,
    session_title: Option<String>,
}

impl SessionAsker {
    /// 为一个会话构造提问器。
    pub fn new(
        inner: Arc<TauriAsker>,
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
impl QuestionAsker for SessionAsker {
    async fn ask(&self, request: &QuestionRequest) -> QuestionAnswer {
        self.inner
            .ask_for(&self.session_id, self.session_title.as_deref(), request)
            .await
    }
}

#[async_trait::async_trait]
impl QuestionAsker for TauriAsker {
    async fn ask(&self, request: &QuestionRequest) -> QuestionAnswer {
        self.ask_for("", None, request).await
    }
}
