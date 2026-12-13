//! 会话搜索：在“人真正看得到的内容”上做 ASCII 大小写不敏感的子串匹配。
//!
//! 日志是唯一事实，所以搜索和别的投影一样回放日志：读事件、折叠成消息，只扫消息
//! 文本（`Part::Text` 与 `Part::Reasoning`）。工具调用参数与会话 header 刻意不在
//! 范围内，因此命中一定指向 transcript 里的内容，而不是实现细节。
//!
//! 关键不变量：单个坏日志只会被跳过，不能让整次搜索失败；缺失的 sessions 目录是
//! 空结果而不是错误；查询前后的空白会被去掉，全空白查询按 BadUsage 处理。

use std::path::Path;

use serde::Serialize;

use std::collections::HashMap;

use drust_core::{Message, SessionId};
use drust_runtime::drust_session::{fold, read_session, Event, EventKind};

use crate::error::{HeadlessError, Result};

/// 调用方没给 limit 时返回的命中数。
const DEFAULT_LIMIT: usize = 20;

/// 任何调用方能拿到的命中数硬上限，防止一个 UI 请求拖垮内存。
const MAX_LIMIT: usize = 200;

/// 片段里命中处两侧各保留的字符数；按字符而不是字节计算，避免切坏多字节字符。
const SNIPPET_CONTEXT_CHARS: usize = 40;

/// 一条文本命中查询的消息。
#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    /// 消息所属会话的 id。
    pub session_id: String,
    /// 会话标题：已记录的，或从首条用户消息推导的。
    pub title: Option<String>,
    /// 记录该消息的事件的 seq；`0` 表示这条消息是折叠时合成的（例如被修复的
    /// tool result，日志里根本没有它），此时 UI 无法跳到具体行。
    pub seq: u64,
    /// 命中消息的角色，小写（例如 `user`）。
    pub role: String,
    /// 第一处命中附近的可读片段，被截断的一侧带 `…`。
    pub snippet: String,
    /// 该消息所有文本部分里出现的次数。
    pub matches: usize,
}

/// 一次查询的全部命中，外加 UI 分页要用的计数。
#[derive(Debug, Clone, Serialize)]
pub struct SearchResults {
    /// 实际生效的查询：去掉首尾空白后的输入。
    pub query: String,
    /// 至少有一条命中的会话数；受 limit 截断后仍按全量统计。
    pub sessions_matched: usize,
    /// 按展示顺序排好的命中：会话从新到旧，消息保持日志顺序。
    pub hits: Vec<SearchHit>,
    /// 有命中被 limit 丢掉时为 true。
    pub truncated: bool,
}

/// 搜索数据目录下所有可读会话。
///
/// 查询是 ASCII 大小写不敏感的子串；会话按 `created_at` 从新到旧排，消息保持
/// transcript 顺序。`limit` 默认 20、上限 200，`truncated` 报告是否有命中被丢。
/// 读不出的会话文件会被跳过，坏日志不会拖垮整次搜索；`sessions` 目录不存在按
/// 空结果处理。
///
/// # Errors
///
/// 去空白后查询为空返回 [`HeadlessError::BadUsage`]；列目录失败返回
/// [`HeadlessError::Io`]。
pub fn search_sessions(
    data_dir: &Path,
    query: &str,
    limit: Option<usize>,
) -> Result<SearchResults> {
    let (effective, needle) = prepare_query(query)?;
    let dir = crate::paths::sessions_dir(data_dir);

    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries.collect::<std::io::Result<Vec<_>>>()?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err.into()),
    };

    let mut matched: Vec<SessionHits> = Vec::new();
    for entry in entries {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(id) = SessionId::parse(stem) else {
            continue;
        };
        // 这个版本读不懂的日志跳过即可：一个坏文件不该把其它会话全部藏起来。
        let Ok(loaded) = read_session(&dir, id) else {
            continue;
        };
        let view = fold(&loaded.header, &loaded.events);
        let title = view
            .state
            .title
            .clone()
            .or_else(|| crate::view::derive_title(&view.messages));
        let seqs = message_seqs(&loaded.events);
        let hits = match_messages(
            loaded.header.id.as_ref(),
            title.as_deref(),
            &view.messages,
            &seqs,
            &needle,
        );
        if !hits.is_empty() {
            matched.push(SessionHits {
                created_at: loaded.header.created_at,
                hits,
            });
        }
    }

    Ok(assemble(effective, matched, limit))
}

/// 只搜索指定的一个会话。
///
/// 匹配与片段规则同 [`search_sessions`]，但只读这一个会话；`sessions_matched`
/// 等价于 0/1。
///
/// # Errors
///
/// 查询为空返回 [`HeadlessError::BadUsage`]，id 不合法返回
/// [`HeadlessError::InvalidSessionId`]，没有日志返回
/// [`HeadlessError::UnknownSession`]，日志存在但读不了返回
/// [`HeadlessError::Session`]。
pub fn search_session(
    data_dir: &Path,
    session_id: &str,
    query: &str,
    limit: Option<usize>,
) -> Result<SearchResults> {
    let (effective, needle) = prepare_query(query)?;
    let (parsed, _) = crate::session_store::session_path(data_dir, session_id)?;
    let dir = crate::paths::sessions_dir(data_dir);
    let loaded = read_session(&dir, parsed)?;
    let view = fold(&loaded.header, &loaded.events);
    let title = view
        .state
        .title
        .clone()
        .or_else(|| crate::view::derive_title(&view.messages));
    let seqs = message_seqs(&loaded.events);
    let mut hits = match_messages(
        loaded.header.id.as_ref(),
        title.as_deref(),
        &view.messages,
        &seqs,
        &needle,
    );
    let sessions_matched = if hits.is_empty() { 0 } else { 1 };
    let limit = effective_limit(limit);
    let truncated = hits.len() > limit;
    hits.truncate(limit);
    Ok(SearchResults {
        query: effective,
        sessions_matched,
        hits,
        truncated,
    })
}

/// 截断前的一个命中会话。
struct SessionHits {
    /// 创建时间，用于从新到旧排序。
    created_at: i64,
    /// 按 transcript 顺序排列的命中。
    hits: Vec<SearchHit>,
}

/// 校验查询，返回展示用原文与折叠后用于匹配的 needle。
fn prepare_query(query: &str) -> Result<(String, String)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(HeadlessError::BadUsage(
            "search needs a non-empty query".to_string(),
        ));
    }
    // ASCII 折叠不改变字节长度，所以在折叠副本里找到的偏移可以原样当作原文的
    // 下标使用。
    Ok((trimmed.to_string(), trimmed.to_ascii_lowercase()))
}

/// 应用默认值与上限，再截断命中列表。
fn assemble(
    effective: String,
    mut sessions: Vec<SessionHits>,
    limit: Option<usize>,
) -> SearchResults {
    sessions.sort_by_key(|session| std::cmp::Reverse(session.created_at));
    let sessions_matched = sessions.len();
    let mut hits: Vec<SearchHit> = sessions
        .into_iter()
        .flat_map(|session| session.hits)
        .collect();
    let limit = effective_limit(limit);
    let truncated = hits.len() > limit;
    hits.truncate(limit);
    SearchResults {
        query: effective,
        sessions_matched,
        hits,
        truncated,
    }
}

/// 把调用方的 limit 收敛到默认值与硬上限之间。
fn effective_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT)
}

/// 建立“消息 id → 首次记录它的事件的 seq”映射。
///
/// 折叠结果不带 seq，而 UI 需要跳到产生命中的那一行，所以这里再回放一遍日志取回
/// 锚点。折叠时合成的消息没有对应事件，自然不在映射里（命中时 seq 记 0）。
fn message_seqs(events: &[Event]) -> HashMap<String, u64> {
    let mut seqs = HashMap::new();
    for event in events {
        let message = match &event.kind {
            EventKind::UserMessage(data) => Some(&data.message),
            EventKind::SystemMessage(data) => Some(&data.message),
            EventKind::DeveloperMessage(data) => Some(&data.message),
            EventKind::AssistantMessage(data) => Some(&data.message),
            EventKind::ToolResult(data) => Some(&data.message),
            EventKind::MessageReplaced(data) => Some(&data.message),
            EventKind::CompactionDone(data) => Some(&data.message),
            _ => None,
        };
        if let Some(message) = message {
            seqs.insert(message.id.to_string(), event.seq);
        }
    }
    seqs
}

/// 每条文本里含 needle 的消息产出一条命中。
fn match_messages(
    session_id: &str,
    title: Option<&str>,
    messages: &[Message],
    seqs: &HashMap<String, u64>,
    needle: &str,
) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    for message in messages {
        let Some((snippet, matches)) = match_message(message, needle) else {
            continue;
        };
        hits.push(SearchHit {
            session_id: session_id.to_string(),
            title: title.map(|title| title.to_string()),
            seq: seqs.get(&message.id.to_string()).copied().unwrap_or(0),
            role: message.role.as_str().to_string(),
            snippet,
            matches,
        });
    }
    hits
}

/// 匹配单条消息：返回第一处命中附近的片段，以及它所有文本/推理部分里的总命中次数。
fn match_message(message: &Message, needle: &str) -> Option<(String, usize)> {
    let mut total = 0usize;
    let mut snippet: Option<String> = None;
    for part in &message.content {
        let Some(text) = part.text_value() else {
            continue;
        };
        // ASCII 折叠不改变字节长度，折叠副本里的下标在原文字符边界上天然合法。
        let folded = text.to_ascii_lowercase();
        let mut occurrences = folded.match_indices(needle).map(|(offset, _)| offset);
        let Some(first) = occurrences.next() else {
            continue;
        };
        total += 1 + occurrences.count();
        if snippet.is_none() {
            snippet = Some(make_snippet(text, first, needle.len()));
        }
    }
    snippet.map(|snippet| (snippet, total))
}

/// 构造命中附近的摘录，被截断的一侧加 `…`。
fn make_snippet(text: &str, match_start: usize, match_len: usize) -> String {
    let match_end = match_start + match_len;
    let (start, cut_before) = context_start(text, match_start);
    let (end, cut_after) = context_end(text, match_end);
    let mut snippet = String::new();
    if cut_before {
        snippet.push('…');
    }
    snippet.push_str(&text[start..end]);
    if cut_after {
        snippet.push('…');
    }
    snippet
}

/// 命中前上下文起点的字节偏移，以及是否发生了截断。
///
/// 按字符而不是按字节往回走，保证不会把多字节字符切一半。
fn context_start(text: &str, match_start: usize) -> (usize, bool) {
    let before = &text[..match_start];
    let mut indices = before.char_indices().rev();
    let mut start = 0;
    for _ in 0..SNIPPET_CONTEXT_CHARS {
        match indices.next() {
            Some((index, _)) => start = index,
            None => return (0, false),
        }
    }
    (start, indices.next().is_some())
}

/// 命中后上下文终点的字节偏移，以及是否发生了截断；同样按字符前进。
fn context_end(text: &str, match_end: usize) -> (usize, bool) {
    let after = &text[match_end..];
    match after.char_indices().nth(SNIPPET_CONTEXT_CHARS) {
        Some((offset, _)) => (match_end + offset, true),
        None => (text.len(), false),
    }
}

#[cfg(test)]
mod tests {
    // 片段截取的纯函数测试：上下文宽度、省略号、多字节字符边界。
    use super::{context_end, context_start, make_snippet};

    #[test]
    /// 命中的两侧都有足够上下文时，片段保留全文且不加省略号。
    fn snippets_keep_context_on_both_sides() {
        let text = "abcdefghij";
        assert_eq!(make_snippet(text, 3, 2), "abcdefghij");
        assert_eq!(context_start(text, 3), (0, false));
        assert_eq!(context_end(text, 5), (text.len(), false));
    }

    #[test]
    /// 一侧被截断时补 `…`，且总长度恰好是 40+命中长度+40 再加两个省略号。
    fn truncated_sides_get_an_ellipsis() {
        let text = "a".repeat(100);
        let snippet = make_snippet(&text, 50, 2);
        assert_eq!(snippet.chars().count(), 1 + 40 + 2 + 40 + 1);
        assert!(snippet.starts_with('…'));
        assert!(snippet.ends_with('…'));
    }

    #[test]
    /// 上下文按字符推进；中文文本里切出来必须是合法字符边界。
    fn context_walks_characters_not_bytes() {
        let text = "日志内容".repeat(20);
        let (start, cut) = context_start(&text, text.len());
        assert!(cut);
        // 这里用字节切片会切穿字符；按字符推进才能落在合法边界上。
        assert!(text.is_char_boundary(start));
        assert_eq!(text[start..].chars().count(), 40);
        let (end, cut) = context_end(&text, 0);
        assert!(cut);
        assert!(text.is_char_boundary(end));
        assert_eq!(text[..end].chars().count(), 40);
    }
}
