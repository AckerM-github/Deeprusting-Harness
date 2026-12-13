//! 压缩：用一段摘要替换对话里较旧的一截。
//!
//! 决策部分是纯函数：[`select_range`] 决定摘要可以替换哪些消息，
//! [`select_range_by_budget`] 把选择收窄到目标大小，[`estimate_tokens`] 是两者
//! 共用的、只按消息计数的估算器，[`compaction_id`] 推导日志要记录的 id。
//! 执行部分 [`compact`] 向同一个 provider 要一次无工具的摘要调用并返回可直接
//! 追加的值。这里不写日志：只有摘要文本真的到达后循环才记录事件，所以摘要
//! 失败不会留下任何痕迹。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use drust_core::{now_ms, Message, MessageId, MessageSource, Part, Role};
use drust_llm::{LlmError, LlmProvider, ModelRequest};

use crate::error::{AgentError, Result};

/// 按预算选块时，为摘要消息预留的 token 数。
///
/// 压缩后的请求是保留下来的尾部再加一条摘要，而摘要的真实大小要等 provider
/// 回复后才知道。留一个宽松的常量，避免仅仅因为这次摘要偏长就选得过度压缩。
pub const SUMMARY_RESERVE_TOKENS: u64 = 512;

/// 什么时候压缩，以及保留多少对话。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionPolicy {
    /// 估算的请求大小超过这个 token 数就压缩；置零表示关闭压缩。
    pub threshold_tokens: u64,
    /// 最新的消息始终保留，绝不进摘要。
    pub keep_recent: usize,
    /// 只有达到这个条数的块才值得做摘要。
    pub min_messages: usize,
    /// 压缩后请求的期望大小，含摘要。
    ///
    /// `None` 保持 [`select_range`] 只按消息条数的行为；`Some` 才会用
    /// [`select_range_by_budget`]。
    pub target_tokens: Option<u64>,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            threshold_tokens: 6000,
            keep_recent: 6,
            min_messages: 4,
            target_tokens: None,
        }
    }
}

impl CompactionPolicy {
    /// 阈值为零即关闭压缩。
    pub fn is_disabled(&self) -> bool {
        self.threshold_tokens == 0
    }
}

/// 何时、以及如何裁剪过长的工具结果。
///
/// 工具输出往往一次就是几万字符，而一次请求真正用到的通常只是开头（错误、
/// 文件头）和结尾（汇总、退出码）。裁剪保留这两头、把中间替换成一段标记，
/// 在不做任何模型调用、不丢关键事实的前提下省下大量 token；原文仍留在会话
/// 日志里，模型需要时可以按标记里的提示去查。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // 接线由 runner 侧完成；在本文件单独交付时先豁免，接线后可删除。
pub struct PrunePolicy {
    /// 正文超过这个字符数（按 Unicode 字符计，不是字节）的工具结果才会被裁剪。
    /// 置零表示关闭裁剪。
    pub threshold_chars: usize,
    /// 裁剪后保留的原文头部字符数。
    pub head_chars: usize,
    /// 裁剪后保留的原文尾部字符数。
    pub tail_chars: usize,
}

impl Default for PrunePolicy {
    fn default() -> Self {
        // 与 DSH 的 tool-result-pruner 一致的保守取值：只有真正超长的输出才剪。
        Self {
            threshold_chars: 8192,
            head_chars: 4096,
            tail_chars: 1024,
        }
    }
}

/// 裁剪处插入的固定标记，`removed` 是被剪掉的字符数。
#[allow(dead_code)] // 见 `PrunePolicy` 上的说明：随 `prune_tool_results` 一起接线后即被使用。
fn prune_marker(removed: usize) -> String {
    format!(
        "\n\n…[pruned {removed} chars of tool output; the full text is in the session log]…\n\n"
    )
}

/// 就地裁剪过长的工具结果，返回被裁剪的消息数。
///
/// 只处理 `role == Role::Tool` 的消息，且正文（所有 [`Part::Text`] 按顺序拼接）
/// 的字符数必须超过 `policy.threshold_chars`；字符按 Unicode 标量值计数，
/// 所以中文不会被当成三个字节。裁剪后消息保留正文开头 `head_chars` 个字符、
/// 一段固定标记、以及结尾 `tail_chars` 个字符；原本分散的多个文本 part 先
/// 拼成一整段再裁，写回为单个 [`Part::Text`]。消息的其它字段（id、角色、
/// 时间、`tool_call_id`、`is_error`、`source`）原样保留。
///
/// 含有 [`Part::Image`] 的工具结果整条跳过，避免多模态附件失去引用；正文总长
/// 不超过 `head_chars + tail_chars` 时同样跳过，因为此时没有任何字符真的会被
/// 剪掉。`threshold_chars == 0` 表示关闭，函数直接返回 0。整个过程只动内存里
/// 的字符串，确定性、不读时钟、不做 I/O。
#[allow(clippy::ptr_arg, dead_code)] // 调用方直接把会话消息表递进来就地改；保持 `&mut Vec<Message>` 便于接线，接线后本行可删。
pub fn prune_tool_results(messages: &mut Vec<Message>, policy: &PrunePolicy) -> usize {
    if policy.threshold_chars == 0 {
        return 0;
    }
    let keep = policy.head_chars.saturating_add(policy.tail_chars);
    let mut pruned = 0;
    for message in messages.iter_mut() {
        if message.role != Role::Tool {
            continue;
        }
        // 多模态结果整条跳过：写回单个 Text part 会把图片一起丢掉。
        if message
            .content
            .iter()
            .any(|part| matches!(part, Part::Image { .. }))
        {
            continue;
        }
        let text = message.text();
        let total = text.chars().count();
        if total <= policy.threshold_chars || total <= keep {
            continue;
        }
        let removed = total - keep;
        let head: String = text.chars().take(policy.head_chars).collect();
        let tail: String = text.chars().skip(total - policy.tail_chars).collect();
        let marker = prune_marker(removed);
        message.content = vec![Part::text(format!("{head}{marker}{tail}"))];
        pruned += 1;
    }
    pruned
}

/// 消息列表的粗略 token 估算：四个字符一个 token，每张图片 256 token，每条消息
/// 再加 4 token 的框架开销。
///
/// 这是本 crate 唯一估算器的「只看消息」视角：
/// [`crate::context::estimate_tokens`] 用同样的规则，另加工具与系统提示开销。
/// 范围选择和记录摘要大小都用它，保证循环不会拿两种不同的估算值相互比较。
pub fn estimate_tokens(messages: &[Message]) -> u64 {
    crate::context::estimate_tokens(messages, &[], None)
}

/// 摘要愿意替换的连续块，用半开区间表示。
///
/// 块总是从最旧的消息开始，并且总停在最新 `keep_recent` 条消息之前，所以最近
/// 一轮对话绝不会丢。返回 `None` 表示这一轮没有值得压缩的内容。
///
/// 唯一的修正：模型请求工具的 assistant 消息与回答它的工具结果必须待在一起。
/// 如果边界会落在这样一对消息之间，就把边界往前挪、多让出一条消息，而不是
/// 产出一个悬空的配对。
///
/// 这是按条数的边界；配置了目标大小时，[`select_range_by_budget`] 会把它收得
/// 更紧。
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

/// `messages` 里每个切分位置对工具配对是否安全。
///
/// `safe[i]` 描述紧挨在 `messages[i]` 之前的切分点，所以返回向量有
/// `messages.len() + 1` 项，最后一项是最后一条消息之后的切分点。切分点安全
/// 的条件是：它之前打开的所有工具调用都已得到回答，且它之后紧跟的消息不是
/// 工具结果——摘要范围既不能开在一段悬空工具交换的中间，也不能开在它上面。
fn tool_safe_cuts(messages: &[Message]) -> Vec<bool> {
    let mut safe = Vec::with_capacity(messages.len() + 1);
    let mut open: HashSet<&str> = HashSet::new();
    for (index, message) in messages.iter().enumerate() {
        safe.push(open.is_empty() && (index == 0 || message.role != Role::Tool));
        for (id, _, _) in message.tool_calls() {
            open.insert(id);
        }
        if message.role == Role::Tool {
            if let Some(call_id) = message.tool_call_id.as_deref() {
                open.remove(call_id);
            }
        }
    }
    safe.push(open.is_empty());
    safe
}

/// 按 token 预算（而不是消息条数）选择最旧的块。
///
/// 块仍从最旧的消息开始，并且每个切分点都保持安全：绝不拆开工具调用与它的
/// 结果，也绝不越过 [`select_range`] 允许的边界，所以最新的 `keep_recent` 条
/// 消息原样保留。在所有允许的切分点里，选择「保留尾部估算 +
/// [`SUMMARY_RESERVE_TOKENS`]」最接近 `policy.target_tokens` 的那个；距离相同
/// 时偏好更大的前缀，也就是压得更狠的切法。
///
/// `target_tokens = None` 时结果与 [`select_range`] 完全一致。如果目标落在允许
/// 切分点能产生的估算范围之外，没有切法能靠近它，就原样返回按条数的
/// [`select_range`] 结果。
pub fn select_range_by_budget(
    messages: &[Message],
    policy: &CompactionPolicy,
) -> Option<(usize, usize)> {
    let Some(target) = policy.target_tokens else {
        return select_range(messages, policy);
    };
    let (_, legacy_end) = select_range(messages, policy)?;
    let cuts = tool_safe_cuts(messages);
    let first = policy.min_messages.max(1);
    let mut best: Option<(u64, usize)> = None;
    let mut cheapest = u64::MAX;
    let mut dearest = 0u64;
    for end in first..=legacy_end {
        if !cuts[end] {
            continue;
        }
        let retained = estimate_tokens(&messages[end..]).saturating_add(SUMMARY_RESERVE_TOKENS);
        cheapest = cheapest.min(retained);
        dearest = dearest.max(retained);
        let distance = retained.abs_diff(target);
        let better = match best {
            None => true,
            Some((best_distance, best_end)) => {
                distance < best_distance || (distance == best_distance && end > best_end)
            }
        };
        if better {
            best = Some((distance, end));
        }
    }
    let Some((_, end)) = best else {
        return select_range(messages, policy);
    };
    // 目标落在可达区间之外时，每个切点的偏差都不小于最近端点，没什么可逼近的：
    // 退回旧的按条数选择。
    if target < cheapest || target > dearest {
        return select_range(messages, policy);
    }
    Some((0, end))
}

/// 确定性的压缩 id：对 session id 与被覆盖首尾消息的 id 求 sha256 后取前缀。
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

/// 一条可以追加为 `compaction.done` 事件的摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compaction {
    /// 由会话与覆盖边界推导出的确定性 id。
    pub compaction_id: String,
    /// 被摘要替换的消息 id，按视图顺序排列。
    pub covers: Vec<MessageId>,
    /// 顶替原来那一块位置的摘要消息。
    pub message: Message,
    /// 被摘要替换的消息条数。
    pub covered: usize,
    /// 摘要自身的估算大小。
    pub summary_tokens: u64,
}

/// 摘要调用的固定指令。
pub(crate) const SUMMARY_SYSTEM_PROMPT: &str = "You compress a long agent transcript into a brief that lets another agent continue the same work without the original messages.

Keep, and only where the transcript carries them: the user's goal and any change to it, decisions already made and why, key file paths and symbols, open TODOs, and errors or lessons learned.

Reply with the summary body only. No greeting, no preamble, no markdown fences, no meta commentary about summarising.";

/// 向 provider 要一份覆盖 `covered` 的摘要。
///
/// 模型没有产出可用文本时返回 `None`：调用方必须让日志保持原样，而不是记录
/// 一条占位事件。
///
/// # Errors
///
/// 取消标志已置位时返回 [`AgentError::Cancelled`]；provider 失败或流式任务
/// panic 时返回 [`AgentError::Provider`]。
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
    let summary_tokens = estimate_tokens(std::slice::from_ref(&message));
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

    fn sized_users(count: usize, chars: usize) -> Vec<Message> {
        (0..count)
            .map(|index| {
                Message::user(
                    "x".repeat(chars),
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
            target_tokens: None,
        }
    }

    fn budget_policy(target: u64) -> CompactionPolicy {
        CompactionPolicy {
            target_tokens: Some(target),
            ..policy()
        }
    }

    #[test]
    fn default_policy_enables_compaction() {
        let policy = CompactionPolicy::default();
        assert_eq!(policy.threshold_tokens, 6000);
        assert_eq!(policy.keep_recent, 6);
        assert_eq!(policy.min_messages, 4);
        assert_eq!(policy.target_tokens, None);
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
            target_tokens: None,
        };
        assert_eq!(select_range(&users(10), &policy), None);
    }

    #[test]
    fn a_tool_call_and_its_result_never_split() {
        let policy = CompactionPolicy {
            threshold_tokens: 100,
            keep_recent: 2,
            min_messages: 2,
            target_tokens: None,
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
        // 5 条消息、保留 2 条：边界本在 3，但会把 call/result 拆开，于是退到 2。
        assert_eq!(select_range(&messages, &policy), Some((0, 2)));
    }

    #[test]
    fn a_clean_boundary_is_left_alone() {
        let policy = CompactionPolicy {
            threshold_tokens: 100,
            keep_recent: 2,
            min_messages: 2,
            target_tokens: None,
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
        // 4 条消息、保留 2 条：边界在 2，正好在两条用户消息之后。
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

    #[test]
    fn estimate_tokens_matches_the_shared_rule() {
        let text = Message::user("x".repeat(400), 0, MessageSource::User);
        assert_eq!(estimate_tokens(std::slice::from_ref(&text)), 4 + 100);
        let image = Message {
            id: MessageId::new(),
            role: Role::User,
            content: vec![Part::Image {
                attachment: "sha256:00".to_string(),
                media_type: drust_core::MediaType::Png,
            }],
            created_at: 0,
            tool_call_id: None,
            is_error: false,
            source: MessageSource::User,
        };
        assert_eq!(estimate_tokens(std::slice::from_ref(&image)), 4 + 256);
        assert_eq!(estimate_tokens(&[text, image]), 4 + 100 + 4 + 256);
        assert_eq!(estimate_tokens(&[]), 0);
    }

    #[test]
    fn a_none_target_keeps_the_legacy_selection() {
        for count in 0..12 {
            for keep_recent in 0..4 {
                let mut policy = policy();
                policy.keep_recent = keep_recent;
                let messages = users(count);
                assert_eq!(
                    select_range_by_budget(&messages, &policy),
                    select_range(&messages, &policy),
                    "count={count} keep_recent={keep_recent}"
                );
            }
        }
    }

    #[test]
    fn a_relaxed_budget_compacts_less() {
        // 每条消息估算为 4 + 400 / 4 = 104 tokens，预留 512，因此切点 2..=8
        // 保留的估算量在 1344 到 720 之间。
        let messages = sized_users(10, 400);
        let relaxed = select_range_by_budget(&messages, &budget_policy(1200));
        let tight = select_range_by_budget(&messages, &budget_policy(750));
        // 离 1200 最近的是切点 3（1240）；离 750 最近的是切点 8（720）。
        assert_eq!(relaxed, Some((0, 3)));
        assert_eq!(tight, Some((0, 8)));
    }

    #[test]
    fn a_tight_budget_compacts_more() {
        let messages = sized_users(10, 400);
        let relaxed = select_range_by_budget(&messages, &budget_policy(1200)).expect("relaxed");
        let tight = select_range_by_budget(&messages, &budget_policy(750)).expect("tight");
        assert!(
            tight.1 > relaxed.1,
            "tight budget kept {} messages, relaxed kept {}",
            messages.len() - tight.1,
            messages.len() - relaxed.1
        );
    }

    #[test]
    fn budget_selection_never_splits_a_tool_pair() {
        let policy = budget_policy(824);
        let call = drust_core::CallId::new();
        let mut messages = sized_users(2, 400);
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
            "x".repeat(400),
            false,
            1_700_000_000_011,
        ));
        messages.extend(sized_users(2, 400));
        // 6 条消息、保留 1 条：旧边界是 5。index 3 前的切点会把 call 与 result
        // 拆开，而它估算 830、距目标只差 6 tokens，所以选择必须退到 index 2。
        let cuts = tool_safe_cuts(&messages);
        assert!(!cuts[3], "the call/result cut must be unsafe");
        assert_eq!(select_range_by_budget(&messages, &policy), Some((0, 2)));
    }

    #[test]
    fn an_equidistant_budget_prefers_the_larger_prefix() {
        // 每条消息估算为 4 + 32 / 4 = 12 tokens。
        let messages = sized_users(10, 32);
        // 保留估算：切点 2 -> 608，切点 3 -> 596；两者距 602 都是 6。
        assert_eq!(
            select_range_by_budget(&messages, &budget_policy(602)),
            Some((0, 3))
        );
    }

    #[test]
    fn an_unreachable_target_falls_back_to_the_legacy_range() {
        let messages = sized_users(10, 400);
        let legacy = select_range(&messages, &policy()).expect("legacy range");
        assert_eq!(
            select_range_by_budget(&messages, &budget_policy(1)),
            Some(legacy)
        );
        assert_eq!(
            select_range_by_budget(&messages, &budget_policy(100_000)),
            Some(legacy)
        );
    }

    #[test]
    fn budget_selection_stays_inside_the_legacy_boundary() {
        let messages = sized_users(10, 400);
        let legacy = select_range(&messages, &policy()).expect("legacy range");
        for target in (0..=2_000).step_by(13) {
            let selected =
                select_range_by_budget(&messages, &budget_policy(target)).expect("selection");
            assert_eq!(selected.0, 0);
            assert!(selected.1 >= 1);
            assert!(
                selected.1 <= legacy.1,
                "target {target} selected {selected:?} past the legacy boundary"
            );
        }
    }

    #[test]
    fn a_zero_threshold_disables_budget_selection() {
        let mut policy = budget_policy(700);
        policy.threshold_tokens = 0;
        assert_eq!(select_range_by_budget(&sized_users(10, 400), &policy), None);
    }

    #[test]
    fn empty_and_single_message_lists_select_nothing() {
        let budget = budget_policy(700);
        assert_eq!(select_range_by_budget(&[], &budget), None);
        assert_eq!(select_range_by_budget(&users(1), &budget), None);
        assert_eq!(select_range_by_budget(&users(1), &policy()), None);
    }

    fn tool_message(text: &str) -> Message {
        let call = drust_core::CallId::new();
        Message::tool_result(call.as_str(), text, false, 1_700_000_000_000)
    }

    fn prune_policy(threshold_chars: usize, head_chars: usize, tail_chars: usize) -> PrunePolicy {
        PrunePolicy {
            threshold_chars,
            head_chars,
            tail_chars,
        }
    }

    #[test]
    fn default_prune_policy_keeps_generous_sizes() {
        let policy = PrunePolicy::default();
        assert_eq!(policy.threshold_chars, 8192);
        assert_eq!(policy.head_chars, 4096);
        assert_eq!(policy.tail_chars, 1024);
    }

    #[test]
    fn a_short_tool_result_is_left_alone() {
        // "hello" 恰好 5 个字符：没有超过阈值，不剪。
        let policy = prune_policy(5, 2, 2);
        let mut messages = vec![tool_message("hello")];
        let before = messages.clone();
        assert_eq!(prune_tool_results(&mut messages, &policy), 0);
        assert_eq!(messages, before);
    }

    #[test]
    fn an_oversized_tool_result_keeps_its_head_and_tail() {
        let policy = prune_policy(100, 40, 10);
        // 200 个 ASCII 字符：留头 40、留尾 10，中间 150 个被剪掉。
        let original = "abcdefghij".repeat(20);
        let mut messages = vec![tool_message(&original)];
        let before = messages[0].clone();
        assert_eq!(prune_tool_results(&mut messages, &policy), 1);

        let message = &messages[0];
        assert_eq!(message.content.len(), 1);
        let text = message.text();
        let marker =
            "\n\n…[pruned 150 chars of tool output; the full text is in the session log]…\n\n";
        assert_eq!(
            text,
            format!("{}{marker}{}", &original[..40], &original[190..])
        );
        assert_eq!(text.chars().count(), 40 + 10 + marker.chars().count());
        assert!(text.contains("…[pruned 150 chars of tool output"));

        // 除正文外的字段都不动。
        assert_eq!(message.id, before.id);
        assert_eq!(message.role, Role::Tool);
        assert_eq!(message.created_at, before.created_at);
        assert_eq!(message.tool_call_id, before.tool_call_id);
        assert_eq!(message.is_error, before.is_error);
        assert_eq!(message.source, before.source);
    }

    #[test]
    fn multiple_text_parts_are_merged_and_pruned_as_one() {
        let policy = prune_policy(10, 4, 4);
        let call = drust_core::CallId::new();
        let mut message = Message::tool_result(call.as_str(), "x", true, 42);
        message.content = vec![
            Part::text("aaaaa"),
            Part::text("bbbbb"),
            Part::text("ccccc"),
        ];
        let mut messages = vec![message];
        assert_eq!(prune_tool_results(&mut messages, &policy), 1);

        let message = &messages[0];
        assert_eq!(message.content.len(), 1);
        assert!(matches!(message.content[0], Part::Text { .. }));
        // 15 个字符拼成一体：留头 4 个 "aaaa"、尾 4 个 "cccc"，剪掉 7 个。
        assert_eq!(
            message.text(),
            "aaaa\n\n…[pruned 7 chars of tool output; the full text is in the session log]…\n\ncccc"
        );
        // 非正文字段保持不变。
        assert!(message.is_error);
        assert_eq!(message.tool_call_id.as_deref(), Some(call.as_str()));
        assert_eq!(message.source, MessageSource::tool(call.as_str()));
    }

    #[test]
    fn a_tool_result_with_an_image_is_never_pruned() {
        let policy = prune_policy(10, 4, 4);
        let call = drust_core::CallId::new();
        let mut message = Message::tool_result(call.as_str(), "x".repeat(100), false, 0);
        message.content.push(Part::Image {
            attachment: "sha256:00".to_string(),
            media_type: drust_core::MediaType::Png,
        });
        let before = message.clone();
        let mut messages = vec![message];
        assert_eq!(prune_tool_results(&mut messages, &policy), 0);
        assert_eq!(messages[0], before);
    }

    #[test]
    fn a_zero_threshold_disables_pruning() {
        let mut messages = vec![tool_message(&"x".repeat(1_000))];
        let before = messages.clone();
        let policy = PrunePolicy {
            threshold_chars: 0,
            ..PrunePolicy::default()
        };
        assert_eq!(prune_tool_results(&mut messages, &policy), 0);
        assert_eq!(messages, before);
    }

    #[test]
    fn pruning_counts_unicode_characters_not_bytes() {
        let policy = prune_policy(100, 10, 5);
        // 100 个汉字 = 100 字符 / 300 字节：按字符计恰好等于阈值，不剪。
        let at_threshold = "中".repeat(100);
        let mut messages = vec![tool_message(&at_threshold)];
        assert_eq!(prune_tool_results(&mut messages, &policy), 0);
        assert_eq!(messages[0].text(), at_threshold);

        // 200 个汉字超过阈值：剪掉 200 - 10 - 5 = 185 个字符。
        let mut messages = vec![tool_message(&"中".repeat(200))];
        assert_eq!(prune_tool_results(&mut messages, &policy), 1);
        let text = messages[0].text();
        let marker =
            "\n\n…[pruned 185 chars of tool output; the full text is in the session log]…\n\n";
        assert_eq!(
            text,
            format!("{}{marker}{}", "中".repeat(10), "中".repeat(5))
        );
        assert_eq!(text.chars().count(), 10 + 5 + marker.chars().count());
        // 剪枝后正文只剩 15 个汉字（每字 3 字节），字节数远大于字符数：按字符计数。
        assert_eq!(text.len(), marker.len() + 15 * "中".len());
    }

    #[test]
    fn the_return_value_counts_pruned_messages() {
        let policy = prune_policy(8, 2, 2);
        let mut messages = vec![
            tool_message("short"),                                  // 5 字符：不动
            tool_message(&"x".repeat(30)),                          // 剪掉 26 个字符
            Message::user("y".repeat(300), 0, MessageSource::User), // 非 tool：不动
            tool_message(&"z".repeat(30)),                          // 剪掉 26 个字符
        ];
        assert_eq!(prune_tool_results(&mut messages, &policy), 2);
        assert_eq!(messages[0].text(), "short");
        assert_eq!(messages[2].text(), "y".repeat(300));
        assert!(messages[1]
            .text()
            .contains("…[pruned 26 chars of tool output"));
        assert!(messages[3]
            .text()
            .contains("…[pruned 26 chars of tool output"));
    }
}
