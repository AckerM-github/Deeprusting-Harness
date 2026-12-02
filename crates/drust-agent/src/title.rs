//! Optional automatic session naming.
//!
//! After a new run has already written its terminal events, the loop can ask
//! the model for one short title and append a `session.title` event. The step
//! is best effort by construction: any failure only skips the event, so naming
//! a session can never fail or alter the turn that triggered it.

/// Limits and sampling options for the one model call that names a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitlePolicy {
    /// Maximum number of characters kept in the final title.
    pub max_chars: usize,
    /// Maximum number of characters of the first user message sent as input.
    pub max_input_chars: usize,
    /// Completion token cap for the titling call.
    pub max_tokens: u32,
}

impl Default for TitlePolicy {
    /// Defaults: 30-character titles, 2000 input characters, 64 output tokens.
    fn default() -> Self {
        Self {
            max_chars: 30,
            max_input_chars: 2000,
            max_tokens: 64,
        }
    }
}

/// Pairs of opening and closing marks stripped from a title.
const PAIRED_MARKS: [(&str, &str); 7] = [
    ("\"", "\""),
    ("'", "'"),
    ("`", "`"),
    ("“", "”"),
    ("‘", "’"),
    ("「", "」"),
    ("《", "》"),
];

/// Turn raw model output into one clean title.
///
/// Only the first line is considered. Surrounding whitespace and paired
/// quotes or backticks are stripped, internal whitespace runs collapse to a
/// single space, and a trailing full stop or exclamation mark is dropped. The
/// result is truncated by characters, not bytes, to `max_chars`; a truncation
/// ends in an ellipsis. Returns `None` when nothing usable is left.
pub fn normalize_title(raw: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let first_line = raw.lines().next().unwrap_or("");
    let unquoted = strip_paired_marks(first_line);
    let collapsed = collapse_whitespace(&unquoted);
    let cleaned = strip_trailing_punctuation(&collapsed);
    if cleaned.is_empty() {
        return None;
    }

    let chars: Vec<char> = cleaned.chars().collect();
    if chars.len() <= max_chars {
        return Some(chars.into_iter().collect());
    }
    let mut truncated: String = chars.into_iter().take(max_chars - 1).collect();
    truncated.push('…');
    Some(truncated)
}

/// Strip surrounding whitespace and any number of paired marks.
fn strip_paired_marks(raw: &str) -> String {
    let mut text = raw.trim();
    loop {
        let mut stripped = None;
        for (open, close) in PAIRED_MARKS {
            if let Some(rest) = text.strip_prefix(open) {
                if let Some(inner) = rest.strip_suffix(close) {
                    stripped = Some(inner.trim());
                    break;
                }
            }
        }
        match stripped {
            Some(inner) => text = inner,
            None => return text.to_string(),
        }
    }
}

/// Collapse every run of whitespace into one space, without edges.
fn collapse_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            pending_space = true;
        } else {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        }
    }
    out
}

/// Drop trailing full stops and exclamation marks, then any trailing space.
fn strip_trailing_punctuation(raw: &str) -> String {
    raw.trim_end_matches(['.', '。', '!', '！'])
        .trim_end()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_sentence_is_kept() {
        assert_eq!(
            normalize_title("Fix the flaky test", 30).as_deref(),
            Some("Fix the flaky test")
        );
        assert_eq!(
            normalize_title("Fix   the\nbuild", 30).as_deref(),
            Some("Fix the")
        );
    }

    #[test]
    fn paired_quotes_and_backticks_are_stripped() {
        assert_eq!(
            normalize_title("\"Fix the build.\"", 30).as_deref(),
            Some("Fix the build")
        );
        assert_eq!(
            normalize_title("「修复构建」", 30).as_deref(),
            Some("修复构建")
        );
        assert_eq!(
            normalize_title("`patch the parser`", 30).as_deref(),
            Some("patch the parser")
        );
        assert_eq!(
            normalize_title("『not a known pair』", 30).as_deref(),
            Some("『not a known pair』")
        );
    }

    #[test]
    fn trailing_punctuation_is_dropped() {
        assert_eq!(normalize_title("Done!", 30).as_deref(), Some("Done"));
        assert_eq!(normalize_title("完成。", 30).as_deref(), Some("完成"));
        assert_eq!(normalize_title("Ready?", 30).as_deref(), Some("Ready?"));
    }

    #[test]
    fn long_titles_are_truncated_by_characters() {
        let title = normalize_title("修复构建流水线并补充集成测试", 6).expect("a title");
        assert_eq!(title.chars().count(), 6);
        assert_eq!(title, "修复构建流…");
    }

    #[test]
    fn blank_input_has_no_title() {
        assert_eq!(normalize_title("", 30), None);
        assert_eq!(normalize_title("   \t ", 30), None);
        assert_eq!(normalize_title("\"\"", 30), None);
        assert_eq!(normalize_title("anything", 0), None);
    }

    #[test]
    fn only_the_first_line_is_used() {
        assert_eq!(
            normalize_title("First line\nsecond line", 30).as_deref(),
            Some("First line")
        );
        assert_eq!(normalize_title("\nsecond line", 30), None);
    }
}
