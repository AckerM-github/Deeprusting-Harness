//! 可选的会话自动命名。
//!
//! 新 run 已经写完终态事件之后，循环可以再向模型要一个短标题、追加一条
//! `session.title` 事件。这一步从设计上就是 best-effort：任何失败只跳过事件，
//! 给会话起名既不会让 run 失败，也不会改动触发它的那个 turn。

/// 给会话命名的那一次模型调用的限制与采样选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitlePolicy {
    /// 最终标题保留的最大字符数。
    pub max_chars: usize,
    /// 作为输入发送的首条用户消息最多截取多少字符。
    pub max_input_chars: usize,
    /// 起标题调用的 completion token 上限。
    pub max_tokens: u32,
}

impl Default for TitlePolicy {
    /// 默认值：标题 30 字符、输入 2000 字符、输出 64 token。
    fn default() -> Self {
        Self {
            max_chars: 30,
            max_input_chars: 2000,
            max_tokens: 64,
        }
    }
}

/// 从标题里剥掉的开闭标点对。
const PAIRED_MARKS: [(&str, &str); 7] = [
    ("\"", "\""),
    ("'", "'"),
    ("`", "`"),
    ("“", "”"),
    ("‘", "’"),
    ("「", "」"),
    ("《", "》"),
];

/// 把模型的原始输出清洗成一个标题。
///
/// 只考虑第一行。先剥掉首尾空白与成对的引号/反引号，内部连续空白压成一个
/// 空格，再去掉结尾的句号或感叹号。结果按字符（不是字节）截到 `max_chars`，
/// 截断时以省略号结尾。没有可用内容时返回 `None`。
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

/// 剥掉首尾空白以及任意层成对标记。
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

/// 把每一段连续空白压成一个空格，且首尾不留空格。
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

/// 去掉结尾的句号与感叹号，再清掉尾随空格。
fn strip_trailing_punctuation(raw: &str) -> String {
    raw.trim_end_matches(['.', '。', '!', '！'])
        .trim_end()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 普通句子原样保留，连续空白与换行只留第一行。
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

    /// 成对引号与反引号被剥掉，未登记的点对保持原样。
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

    /// 结尾句号/感叹号去掉，问号保留。
    #[test]
    fn trailing_punctuation_is_dropped() {
        assert_eq!(normalize_title("Done!", 30).as_deref(), Some("Done"));
        assert_eq!(normalize_title("完成。", 30).as_deref(), Some("完成"));
        assert_eq!(normalize_title("Ready?", 30).as_deref(), Some("Ready?"));
    }

    /// 超长标题按字符截断并以省略号结尾。
    #[test]
    fn long_titles_are_truncated_by_characters() {
        let title = normalize_title("修复构建流水线并补充集成测试", 6).expect("a title");
        assert_eq!(title.chars().count(), 6);
        assert_eq!(title, "修复构建流…");
    }

    /// 空输入、纯空白、空引号与零上限都得不到标题。
    #[test]
    fn blank_input_has_no_title() {
        assert_eq!(normalize_title("", 30), None);
        assert_eq!(normalize_title("   \t ", 30), None);
        assert_eq!(normalize_title("\"\"", 30), None);
        assert_eq!(normalize_title("anything", 0), None);
    }

    /// 只用第一行；首行为空时没有标题。
    #[test]
    fn only_the_first_line_is_used() {
        assert_eq!(
            normalize_title("First line\nsecond line", 30).as_deref(),
            Some("First line")
        );
        assert_eq!(normalize_title("\nsecond line", 30), None);
    }
}
