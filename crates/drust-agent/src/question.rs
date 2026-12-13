//! Asking the user a question in the middle of a turn.
//!
//! A model call cannot block on stdin: the loop writes `question.requested`,
//! waits through this seam, then writes `question.answered` and a tool result.
//! The seam is deliberately tiny so a headless run can fail closed and the
//! desktop can forward the question to a dialog.

use std::sync::Arc;

use async_trait::async_trait;

/// One question the agent wants a human to answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionRequest {
    /// Identifier written to the session log, derived from the tool call.
    pub question_id: String,
    /// The question text, already shown to the user.
    pub question: String,
    /// Suggested answers; empty when the model only wants free text.
    pub options: Vec<String>,
    /// Whether an answer outside `options` is allowed.
    pub allow_custom: bool,
}

/// What came back from the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionAnswer {
    /// The user picked an option or typed an answer.
    Answered(String),
    /// The user closed the question without answering.
    Dismissed,
    /// Nobody answered before the deadline.
    TimedOut,
    /// This host has no way to reach a human.
    Unavailable,
}

impl QuestionAnswer {
    /// The log value for `question.answered.by`.
    pub fn by(&self) -> &'static str {
        match self {
            QuestionAnswer::Answered(_) => "user",
            QuestionAnswer::Dismissed => "user",
            QuestionAnswer::TimedOut => "timeout",
            QuestionAnswer::Unavailable => "unavailable",
        }
    }

    /// The answer text, when there is one.
    pub fn text(&self) -> Option<String> {
        match self {
            QuestionAnswer::Answered(text) => Some(text.clone()),
            _ => None,
        }
    }
}

/// The seam a host implements to reach a human.
#[async_trait]
pub trait QuestionAsker: Send + Sync {
    /// Ask one question and wait for the answer.
    async fn ask(&self, request: &QuestionRequest) -> QuestionAnswer;
}

/// An asker for hosts with no user: every question fails closed.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoUser;

#[async_trait]
impl QuestionAsker for NoUser {
    async fn ask(&self, _request: &QuestionRequest) -> QuestionAnswer {
        QuestionAnswer::Unavailable
    }
}

/// Share an asker with the loop.
pub type SharedQuestionAsker = Arc<dyn QuestionAsker>;
