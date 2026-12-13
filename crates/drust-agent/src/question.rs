//! 在一个 turn 中途向用户提问。
//!
//! 模型调用不能阻塞在 stdin 上：循环先写 `question.requested`，经这个 seam
//! 等待，再写 `question.answered` 与一条工具结果。seam 刻意做得极小，headless
//! run 可以 fail-closed，桌面端可以把问题转成对话框。

use std::sync::Arc;

use async_trait::async_trait;

/// agent 希望真人回答的一个问题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionRequest {
    /// 写进会话日志的标识，由工具调用推导而来。
    pub question_id: String,
    /// 问题正文，已经展示给用户。
    pub question: String,
    /// 建议答案；为空表示模型只想要自由文本。
    pub options: Vec<String>,
    /// 是否允许回答 `options` 之外的答案。
    pub allow_custom: bool,
}

/// 用户那边回来的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionAnswer {
    /// 用户选了某个选项或自己输入了答案。
    Answered(String),
    /// 用户没回答就关掉了问题。
    Dismissed,
    /// 到截止时间仍无人回答。
    TimedOut,
    /// 这个宿主没有办法触达真人。
    Unavailable,
}

impl QuestionAnswer {
    /// 写进 `question.answered.by` 的日志取值。
    pub fn by(&self) -> &'static str {
        match self {
            QuestionAnswer::Answered(_) => "user",
            QuestionAnswer::Dismissed => "user",
            QuestionAnswer::TimedOut => "timeout",
            QuestionAnswer::Unavailable => "unavailable",
        }
    }

    /// 有答案文本时返回它，否则为 `None`。
    pub fn text(&self) -> Option<String> {
        match self {
            QuestionAnswer::Answered(text) => Some(text.clone()),
            _ => None,
        }
    }
}

/// 宿主为了触达真人而实现的 seam。
#[async_trait]
pub trait QuestionAsker: Send + Sync {
    /// 提出一个问题并等待答案。
    async fn ask(&self, request: &QuestionRequest) -> QuestionAnswer;
}

/// 没有用户的宿主用这个 asker：每个问题都 fail-closed。
#[derive(Debug, Default, Clone, Copy)]
pub struct NoUser;

#[async_trait]
impl QuestionAsker for NoUser {
    async fn ask(&self, _request: &QuestionRequest) -> QuestionAnswer {
        QuestionAnswer::Unavailable
    }
}

/// 把 asker 共享给循环。
pub type SharedQuestionAsker = Arc<dyn QuestionAsker>;
