//! Turning a folded session into one model request.

use drust_core::Message;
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
                drust_core::Part::Text { text } | drust_core::Part::Reasoning { text } => {
                    total += chars_to_tokens(text.len());
                }
                drust_core::Part::ToolCall {
                    name, arguments, ..
                } => {
                    total += chars_to_tokens(name.len() + arguments.len());
                }
                drust_core::Part::Image { .. } => total += 256,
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
pub fn plan(view: &SessionView, registry: &Registry, system: Option<&str>) -> ContextPlan {
    let specs = registry.specs();
    let tools: Vec<ToolSpec> = specs
        .iter()
        .map(|spec| ToolSpec {
            name: spec.name.clone(),
            description: spec.description.clone(),
            parameters: spec.schema.clone(),
        })
        .collect();
    let estimated_tokens = estimate_tokens(&view.messages, &specs, system);
    ContextPlan {
        messages: view.messages.clone(),
        system: system.map(str::to_string),
        tools,
        estimated_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drust_core::MessageSource;

    #[test]
    fn estimate_grows_with_content() {
        let short = vec![Message::user("hi", 0, MessageSource::User)];
        let long = vec![Message::user("x".repeat(4000), 0, MessageSource::User)];
        assert!(estimate_tokens(&long, &[], None) > estimate_tokens(&short, &[], None));
        assert_eq!(estimate_tokens(&[], &[], Some("abcd")), 1);
    }
}
