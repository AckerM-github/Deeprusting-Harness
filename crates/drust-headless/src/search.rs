//! Session search: ASCII case-insensitive substring matching over what a
//! human actually sees.
//!
//! The log is the only fact, so search replays it like every other projection:
//! read the events, fold them into messages, and scan only message text
//! (`Part::Text` and `Part::Reasoning`). Tool-call arguments and the session
//! header are deliberately out of scope, so a hit always points at something
//! in the transcript rather than at an implementation detail.

use std::path::Path;

use serde::Serialize;

use std::collections::HashMap;

use drust_core::{Message, SessionId};
use drust_runtime::drust_session::{fold, read_session, Event, EventKind};

use crate::error::{HeadlessError, Result};

/// Hits returned when the caller does not pass a limit.
const DEFAULT_LIMIT: usize = 20;

/// Most hits any caller can ever receive.
const MAX_LIMIT: usize = 200;

/// Characters of context kept on each side of a match in a snippet.
const SNIPPET_CONTEXT_CHARS: usize = 40;

/// One message whose text matched the query.
#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    /// Id of the session the message belongs to.
    pub session_id: String,
    /// Session title: recorded, or derived from the first user line.
    pub title: Option<String>,
    /// Sequence of the event that recorded the message, or `0` when the
    /// message was synthesised by the fold (for example a repaired tool
    /// result, which never appears in the log).
    pub seq: u64,
    /// Role of the matching message, lowercase (for example `user`).
    pub role: String,
    /// Readable excerpt around the first match, with `…` on a cut side.
    pub snippet: String,
    /// Number of occurrences inside the message's text parts.
    pub matches: usize,
}

/// Every hit for one query, plus the counters a UI needs to page results.
#[derive(Debug, Clone, Serialize)]
pub struct SearchResults {
    /// The effective query: the input with surrounding whitespace removed.
    pub query: String,
    /// Sessions with at least one hit, including sessions past the limit.
    pub sessions_matched: usize,
    /// Hits in display order: sessions newest first, messages in log order.
    pub hits: Vec<SearchHit>,
    /// True when the limit dropped at least one hit.
    pub truncated: bool,
}

/// Search every readable session under the data directory.
///
/// A query is an ASCII case-insensitive substring. Sessions are ordered by
/// `created_at`, newest first; messages keep their transcript order. `limit`
/// defaults to 20 and is capped at 200, and `truncated` reports whether hits
/// were dropped. An unreadable session file is skipped so one bad log cannot
/// break the whole search; a missing `sessions` directory is an empty result,
/// not an error.
///
/// # Errors
///
/// Returns [`HeadlessError::BadUsage`] when the trimmed query is empty, and
/// [`HeadlessError::Io`] when the sessions directory cannot be listed.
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
        // A log this build cannot read is skipped; one bad file must not hide
        // every other session.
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

/// Search one named session under the data directory.
///
/// Same matching and snippet rules as [`search_sessions`], but only the
/// requested session is read. `sessions_matched` is 1 when the session has a
/// hit and 0 otherwise.
///
/// # Errors
///
/// Returns [`HeadlessError::BadUsage`] when the trimmed query is empty,
/// [`HeadlessError::InvalidSessionId`] when the id does not parse,
/// [`HeadlessError::UnknownSession`] when no log exists for it, and
/// [`HeadlessError::Session`] when the log exists but cannot be read.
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

/// Sessions that matched, before the limit is applied.
struct SessionHits {
    /// Creation time, used for the newest-first ordering.
    created_at: i64,
    /// Hits in transcript order.
    hits: Vec<SearchHit>,
}

/// Validate the query and return the display form plus the folded needle.
fn prepare_query(query: &str) -> Result<(String, String)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(HeadlessError::BadUsage(
            "search needs a non-empty query".to_string(),
        ));
    }
    // ASCII folding preserves byte lengths, so match offsets stay valid
    // indices in the original text.
    Ok((trimmed.to_string(), trimmed.to_ascii_lowercase()))
}

/// Apply the default and cap, then cut the hit list.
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

/// Resolve the caller's limit against the default and the hard cap.
fn effective_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT)
}

/// Map a message id to the sequence of the event that first recorded it.
///
/// The fold hands back messages without their sequence, and a UI wants to jump
/// to the line that produced a hit, so this replays the log once more to
/// recover the anchor. Messages the fold synthesised have no event and simply
/// miss from the map.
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

/// Collect one hit per message whose text parts contain the needle.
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

/// Match one message, returning a snippet around the first hit and the total
/// occurrence count across its text and reasoning parts.
fn match_message(message: &Message, needle: &str) -> Option<(String, usize)> {
    let mut total = 0usize;
    let mut snippet: Option<String> = None;
    for part in &message.content {
        let Some(text) = part.text_value() else {
            continue;
        };
        // ASCII folding preserves byte lengths, so indices found in the
        // folded copy are char boundaries in the original text.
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

/// Build an excerpt around the match, adding `…` on a truncated side.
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

/// Byte offset of the context start before a match, plus whether text was cut.
///
/// Walks backwards by characters, never bytes, so a multi-byte character is
/// never split.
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

/// Byte offset of the context end after a match, plus whether text was cut.
fn context_end(text: &str, match_end: usize) -> (usize, bool) {
    let after = &text[match_end..];
    match after.char_indices().nth(SNIPPET_CONTEXT_CHARS) {
        Some((offset, _)) => (match_end + offset, true),
        None => (text.len(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::{context_end, context_start, make_snippet};

    #[test]
    fn snippets_keep_context_on_both_sides() {
        let text = "abcdefghij";
        assert_eq!(make_snippet(text, 3, 2), "abcdefghij");
        assert_eq!(context_start(text, 3), (0, false));
        assert_eq!(context_end(text, 5), (text.len(), false));
    }

    #[test]
    fn truncated_sides_get_an_ellipsis() {
        let text = "a".repeat(100);
        let snippet = make_snippet(&text, 50, 2);
        assert_eq!(snippet.chars().count(), 1 + 40 + 2 + 40 + 1);
        assert!(snippet.starts_with('…'));
        assert!(snippet.ends_with('…'));
    }

    #[test]
    fn context_walks_characters_not_bytes() {
        let text = "日志内容".repeat(20);
        let (start, cut) = context_start(&text, text.len());
        assert!(cut);
        // A byte slice here would not be a char boundary; the char walk keeps
        // it one.
        assert!(text.is_char_boundary(start));
        assert_eq!(text[start..].chars().count(), 40);
        let (end, cut) = context_end(&text, 0);
        assert!(cut);
        assert!(text.is_char_boundary(end));
        assert_eq!(text[..end].chars().count(), 40);
    }
}
