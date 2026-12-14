//! 把折叠后的会话装配成一次模型请求。
//!
//! 纯函数、不做 I/O、不读时钟：输入是折叠出的 `SessionView`、工具注册表与
//! 系统提示，输出是 `ContextPlan`。运行时环境（cwd、本地时间）只附加在最新
//! 一条用户消息上、只发送不落盘，从而让 system prompt 跨 turn 逐字节一致，
//! provider 可以复用它的 prompt cache。

use drust_core::{Message, Part, Role};
use drust_llm::ToolSpec;
use drust_session::SessionView;
use drust_tools::{Registry, ToolSpecView};

/// 一次模型请求，外加循环需要的记账信息。
#[derive(Debug, Clone)]
pub struct ContextPlan {
    /// 要发送的对话。
    pub messages: Vec<Message>,
    /// 系统提示；未配置时为 `None`。
    pub system: Option<String>,
    /// 工具规格表。
    pub tools: Vec<ToolSpec>,
    /// provider 回报真实用量前使用的廉价上界估算。
    pub estimated_tokens: u64,
}

/// 粗略 token 估算：四个字符一个 token，再按消息条数与工具规格加固定开销。
/// 刻意偏保守；provider 回报的真实 usage 才是权威值。
pub fn estimate_tokens(messages: &[Message], tools: &[ToolSpecView], system: Option<&str>) -> u64 {
    estimate_with_tool_descriptions(
        messages,
        tools.iter().map(|tool| tool.description.as_str()),
        system,
    )
}

/// 按最终请求（含拦截器改过的 tools）估算 token 上界；规则与 [estimate_tokens] 相同。
pub(crate) fn estimate_request_tokens(
    messages: &[Message],
    tools: &[ToolSpec],
    system: Option<&str>,
) -> u64 {
    estimate_with_tool_descriptions(
        messages,
        tools.iter().map(|tool| tool.description.as_str()),
        system,
    )
}

fn estimate_with_tool_descriptions<'a>(
    messages: &[Message],
    tool_descriptions: impl Iterator<Item = &'a str>,
    system: Option<&str>,
) -> u64 {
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
    for description in tool_descriptions {
        total += 8 + chars_to_tokens(description.len());
    }
    total
}

fn chars_to_tokens(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(4)
}

/// 基于折叠后的视图装配下一步请求。
///
/// `runtime_context` 是易变的每 turn 环境（cwd、本地时间）：它只发送、从不
/// 写进日志，并附加在最新一条用户消息上，这样 system prompt 跨 turn 保持
/// 逐字节一致，provider 能复用 prompt cache。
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

/// 把 `context` 前置到最新一条用户消息的正文里，日志不受影响。
///
/// 没有用户消息的 turn（例如续跑的 run）不做任何事：没有诚实的落点可以放
/// 这段文本。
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

    /// 估算随正文变长；空消息列表 + 系统提示时只算系统提示。
    #[test]
    fn estimate_grows_with_content() {
        let short = vec![Message::user("hi", 0, MessageSource::User)];
        let long = vec![Message::user("x".repeat(4000), 0, MessageSource::User)];
        assert!(estimate_tokens(&long, &[], None) > estimate_tokens(&short, &[], None));
        assert_eq!(estimate_tokens(&[], &[], Some("abcd")), 1);
    }

    /// 运行时环境只进最新一条用户消息，更早的消息保持不变。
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

    /// 没有任何用户消息时，运行时环境被丢弃而不是硬塞进别处。
    #[test]
    fn runtime_context_without_a_user_message_is_dropped() {
        let mut messages = vec![assistant_text("hi")];
        attach_runtime_context(&mut messages, "ctx");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "hi");
    }
}
