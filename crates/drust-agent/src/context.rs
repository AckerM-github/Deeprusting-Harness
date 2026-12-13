//! Turning a folded session into one model request.

use drust_core::{Message, Part, Role};
use drust_llm::ToolSpec;
use drust_session::SessionView;
use drust_tools::{Registry, ToolSpecView};

/// One model request, plus the accounting the loop needs.
#[derive(Debug, Clone)]
pub struct ContextPlan {
    /// Conversation to send.
    pub messages: Vec<Message>,
    /// System prompt, when configured.
    pub system: Option<String>,
    /// Tool specs.
    pub tools: Vec<ToolSpec>,
    /// Cheap upper-bound estimate used before the provider reports usage.
    pub estimated_tokens: u64,
}

/// Rough token estimate: four characters per token, plus per-message and
/// per-tool overhead. Deliberately pessimistic; provider usage is authoritative.
pub fn estimate_tokens(messages: &[Message], tools: &[ToolSpecView], system: Option<&str>) -> u64 {
    let mut total = system.map(|text| chars_to_tokens(text.len())).unwrap_or(0);
    total += 4 * messages.len() as u64;
    for message in messages {
        for part in &message.content {
            match part {
                Part::Text { text } | Part::Reasoning { text } => {
                    total += chars_to_tokens(text.len());
                }
                Part::ToolCall {
                    name, arguments, ..
                } => {
                    total += chars_to_tokens(name.len() + arguments.len());
                }
                Part::Image { .. } => total += 256,
            }
        }
    }
    for tool in tools {
        total += 8 + chars_to_tokens(tool.description.len());
    }
    total
}

fn chars_to_tokens(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(4)
}

/// Build the request for the next step from the folded view.
///
/// `runtime_context` is volatile per-turn environment (cwd, local time). It is
/// only ever sent, never written to the log, and it is attached to the newest
/// user message so the system prompt stays byte-identical across turns and
/// providers can reuse their prompt cache.
pub fn plan(
    view: &SessionView,
    registry: &Registry,
    system: Option<&str>,
    runtime_context: Option<&str>,
) -> ContextPlan {
    let specs = registry.specs();
    let tools: Vec<ToolSpec> = specs
        .iter()
        .map(|spec| ToolSpec {
            name: spec.name.clone(),
            description: spec.description.clone(),
            parameters: spec.schema.clone(),
        })
        .collect();
    let mut messages = view.messages.clone();
    if let Some(context) = runtime_context.filter(|text| !text.is_empty()) {
        attach_runtime_context(&mut messages, context);
    }
    let estimated_tokens = estimate_tokens(&messages, &specs, system);
    ContextPlan {
        messages,
        system: system.map(str::to_string),
        tools,
        estimated_tokens,
    }
}

/// Prepend `context` to the newest user message, keeping the log untouched.
///
/// A turn with no user message (a resumed run) is left alone: there is nowhere
/// honest to put the text.
fn attach_runtime_context(messages: &mut [Message], context: &str) {
    let Some(message) = messages.iter_mut().rev().find(|m| m.role == Role::User) else {
        return;
    };
    for part in &mut message.content {
        if let Part::Text { text } = part {
            let mut combined = String::with_capacity(context.len() + 2 + text.len());
            combined.push_str(context);
            combined.push_str("\n\n");
            combined.push_str(text);
            *text = combined;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_core::MessageSource;

    fn assistant_text(text: &str) -> Message {
        Message::assistant(
            vec![Part::Text {
                text: text.to_string(),
            }],
            0,
            MessageSource::System,
        )
    }

    #[test]
    fn estimate_grows_with_content() {
        let short = vec![Message::user("hi", 0, MessageSource::User)];
        let long = vec![Message::user("x".repeat(4000), 0, MessageSource::User)];
        assert!(estimate_tokens(&long, &[], None) > estimate_tokens(&short, &[], None));
        assert_eq!(estimate_tokens(&[], &[], Some("abcd")), 1);
    }

    #[test]
    fn runtime_context_goes_into_the_newest_user_message_only() {
        let mut messages = vec![
            Message::user("first", 0, MessageSource::User),
            Message::user("second", 1, MessageSource::User),
        ];
        attach_runtime_context(&mut messages, "ctx");
        assert_eq!(messages[0].text(), "first");
        assert_eq!(messages[1].text(), "ctx\n\nsecond");
    }

    #[test]
    fn runtime_context_without_a_user_message_is_dropped() {
        let mut messages = vec![assistant_text("hi")];
        attach_runtime_context(&mut messages, "ctx");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "hi");
    }
}
