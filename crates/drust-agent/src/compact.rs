//! Compaction: replacing an old stretch of the transcript with a summary.
//!
//! The decision half of this module is pure: [`select_range`] says which
//! messages a summary may replace, and [`compaction_id`] derives the id the
//! log will record. The execution half, [`compact`], asks the same provider for
//! one tool-free summarisation call and returns a ready-to-append value. Nothing
//! here writes to the log; the loop only records the event after the summary
//! text actually arrived, so a failed summarisation leaves no trace.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use drust_core::{now_ms, Message, MessageId, MessageSource, Role};
use drust_llm::{LlmError, LlmProvider, ModelRequest};
use drust_tools::ToolSpecView;

use crate::context::estimate_tokens;
use crate::error::{AgentError, Result};

/// When to compact, and how much of the transcript to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionPolicy {
    /// Compact once the estimated request size exceeds this many tokens.
    /// Zero disables compaction.
    pub threshold_tokens: u64,
    /// Newest messages always kept, never summarised.
    pub keep_recent: usize,
    /// A block is only worth a summary at this size or larger.
    pub min_messages: usize,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            threshold_tokens: 6000,
            keep_recent: 6,
            min_messages: 4,
        }
    }
}

impl CompactionPolicy {
    /// A zero threshold turns compaction off.
    pub fn is_disabled(&self) -> bool {
        self.threshold_tokens == 0
    }
}

/// The contiguous block a summary would replace, as a half-open range.
///
/// The block always starts at the oldest message and always stops before the
/// newest `keep_recent` messages, so the most recent exchange is never lost.
/// `None` means there is nothing worth compacting this round.
///
/// The one adjustment: a model turn that asked for tools and the tool results
/// that answer it must stay together. If the boundary would fall between such
/// an assistant message and its following tool message, the boundary moves
/// earlier, giving up one more message rather than producing a dangling pair.
pub fn select_range(messages: &[Message], policy: &CompactionPolicy) -> Option<(usize, usize)> {
    if policy.is_disabled() {
        return None;
    }
    if messages.len() < policy.min_messages.saturating_add(policy.keep_recent) {
        return None;
    }
    let mut end = messages.len() - policy.keep_recent;
    while end > 0
        && messages[end - 1].role == Role::Assistant
        && messages[end - 1].has_tool_calls()
        && messages
            .get(end)
            .is_some_and(|message| message.role == Role::Tool)
    {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    Some((0, end))
}

/// Deterministic compaction id: a prefix of sha256 over the session id and the
/// ids of the first and last covered message.
pub fn compaction_id(session_id: &str, first: &MessageId, last: &MessageId) -> String {
    let mut hasher = Sha256::new();
    hasher.update(session_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(first.as_str().as_bytes());
    hasher.update(b"\n");
    hasher.update(last.as_str().as_bytes());
    let digest = hasher.finalize();
    format!("cmp_{}", hex::encode(&digest[..8]))
}

/// One summary ready to be appended as a `compaction.done` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compaction {
    /// Deterministic id derived from the session and the covered bounds.
    pub compaction_id: String,
    /// Message ids the summary replaces, in view order.
    pub covers: Vec<MessageId>,
    /// The summary message that now stands where the block stood.
    pub message: Message,
    /// Number of messages the summary replaces.
    pub covered: usize,
    /// Estimated size of the summary itself.
    pub summary_tokens: u64,
}

/// Standing instruction for the summarisation call.
pub(crate) const SUMMARY_SYSTEM_PROMPT: &str = "You compress a long agent transcript into a brief that lets another agent continue the same work without the original messages.

Keep, and only where the transcript carries them: the user's goal and any change to it, decisions already made and why, key file paths and symbols, open TODOs, and errors or lessons learned.

Reply with the summary body only. No greeting, no preamble, no markdown fences, no meta commentary about summarising.";

/// Ask the provider for one summary of `covered`.
///
/// Returns `None` when the model produced no usable text: the caller must then
/// leave the log alone rather than record a placeholder event.
pub(crate) async fn compact(
    provider: &Arc<dyn LlmProvider>,
    model: &str,
    session_id: &str,
    covered: &[Message],
    cancel: &Arc<AtomicBool>,
) -> Result<Option<Compaction>> {
    let (Some(first), Some(last)) = (covered.first(), covered.last()) else {
        return Ok(None);
    };
    if cancel.load(Ordering::SeqCst) {
        return Err(AgentError::Cancelled);
    }
    let id = compaction_id(session_id, &first.id, &last.id);
    let request = ModelRequest {
        model: model.to_string(),
        system: Some(SUMMARY_SYSTEM_PROMPT.to_string()),
        messages: covered.to_vec(),
        tools: Vec::new(),
        temperature: Some(0.0),
        max_tokens: None,
    };
    let provider = provider.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let task = tokio::spawn(async move { provider.stream(request, tx).await });
    while rx.recv().await.is_some() {}
    let reply = match task.await {
        Ok(Ok(reply)) => reply,
        Ok(Err(LlmError::Cancelled)) => return Err(AgentError::Cancelled),
        Ok(Err(err)) => return Err(AgentError::Provider(err)),
        Err(join) => {
            let detail = format!("summary task failed: {join}");
            return Err(AgentError::Provider(LlmError::Transport(detail)));
        }
    };
    let text = reply.text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let message = Message::user(
        text.to_string(),
        now_ms(),
        MessageSource::Compaction {
            compaction_id: id.clone(),
        },
    );
    let summary_tokens =
        estimate_tokens(std::slice::from_ref(&message), &[] as &[ToolSpecView], None);
    Ok(Some(Compaction {
        compaction_id: id,
        covers: covered.iter().map(|message| message.id.clone()).collect(),
        message,
        covered: covered.len(),
        summary_tokens,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_core::Part;

    fn users(count: usize) -> Vec<Message> {
        (0..count)
            .map(|index| {
                Message::user(
                    format!("message {index}"),
                    1_700_000_000_000 + index as i64,
                    MessageSource::User,
                )
            })
            .collect()
    }

    fn policy() -> CompactionPolicy {
        CompactionPolicy {
            threshold_tokens: 100,
            keep_recent: 2,
            min_messages: 2,
        }
    }

    #[test]
    fn default_policy_enables_compaction() {
        let policy = CompactionPolicy::default();
        assert_eq!(policy.threshold_tokens, 6000);
        assert_eq!(policy.keep_recent, 6);
        assert_eq!(policy.min_messages, 4);
        assert!(!policy.is_disabled());
        assert!(CompactionPolicy {
            threshold_tokens: 0,
            ..CompactionPolicy::default()
        }
        .is_disabled());
    }

    #[test]
    fn too_few_messages_are_not_compacted() {
        let policy = policy();
        assert_eq!(select_range(&users(3), &policy), None);
        assert_eq!(select_range(&users(4), &policy), Some((0, 2)));
    }

    #[test]
    fn keep_recent_bounds_the_block() {
        let policy = policy();
        assert_eq!(select_range(&users(10), &policy), Some((0, 8)));
    }

    #[test]
    fn zero_threshold_disables_selection() {
        let policy = CompactionPolicy {
            threshold_tokens: 0,
            keep_recent: 0,
            min_messages: 0,
        };
        assert_eq!(select_range(&users(10), &policy), None);
    }

    #[test]
    fn a_tool_call_and_its_result_never_split() {
        let policy = CompactionPolicy {
            threshold_tokens: 100,
            keep_recent: 2,
            min_messages: 2,
        };
        let call = drust_core::CallId::new();
        let mut messages = users(2);
        messages.push(Message::assistant(
            vec![Part::ToolCall {
                id: call.as_str().to_string(),
                name: "echo".to_string(),
                arguments: "{}".to_string(),
            }],
            1_700_000_000_010,
            MessageSource::model("p", "m"),
        ));
        messages.push(Message::tool_result(
            call.as_str(),
            "ok",
            false,
            1_700_000_000_011,
        ));
        messages.push(Message::user(
            "after",
            1_700_000_000_012,
            MessageSource::User,
        ));
        // len 5, keep 2 => boundary at 3, which would split call/result => move to 2.
        assert_eq!(select_range(&messages, &policy), Some((0, 2)));
    }

    #[test]
    fn a_clean_boundary_is_left_alone() {
        let policy = CompactionPolicy {
            threshold_tokens: 100,
            keep_recent: 2,
            min_messages: 2,
        };
        let call = drust_core::CallId::new();
        let mut messages = users(2);
        messages.push(Message::assistant(
            vec![Part::ToolCall {
                id: call.as_str().to_string(),
                name: "echo".to_string(),
                arguments: "{}".to_string(),
            }],
            1_700_000_000_010,
            MessageSource::model("p", "m"),
        ));
        messages.push(Message::tool_result(
            call.as_str(),
            "ok",
            false,
            1_700_000_000_011,
        ));
        // len 4, keep 2 => boundary at 2, right after the two user messages.
        assert_eq!(select_range(&messages, &policy), Some((0, 2)));
    }

    #[test]
    fn compaction_id_is_deterministic_and_prefixed() {
        let first = MessageId::new();
        let last = MessageId::new();
        let id = compaction_id("session-1", &first, &last);
        assert_eq!(id, compaction_id("session-1", &first, &last));
        assert!(id.starts_with("cmp_"));
        assert_eq!(id.len(), 4 + 16);
        assert!(id[4..]
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(id, compaction_id("session-2", &first, &last));
    }
}
