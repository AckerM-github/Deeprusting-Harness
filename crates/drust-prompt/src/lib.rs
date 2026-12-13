//! 可装配的系统提示：把「系统提示」从单个字符串拆成按序拼接的段落。
//!
//! 调用方用 [`PromptBuilder`] 逐段登记内容，[`PromptBuilder::render`] 按
//! `priority` 升序把它们拼成 Markdown。项目指令由
//! [`PromptBuilder::instruction_file`] / [`PromptBuilder::discover_instructions`]
//! 从 `AGENTS.md` 读取。系统提示必须逐字节稳定才能命中 provider 的前缀缓存，
//! 因此工作目录、本地时间这类易变内容不再进入系统提示：它们由
//! [`render_runtime_context`] 单独渲染，[`time_context`] 仅为兼容既有调用方
//! 保留。本 crate 不做 provider、工具或会话相关的决策，只负责「把提示装配成
//! 文本」。

mod chrono_free;
#[cfg(test)]
mod tests;

pub use chrono_free::{TimeParts, Weekday};

use std::io::Read;
use std::path::{Path, PathBuf};

/// 单个指令文件最多读取的字节数（8 KiB）；更长的文件截断并标注 `[truncated]`。
pub const MAX_INSTRUCTION_BYTES: usize = 8 * 1024;

/// [`PromptBuilder::discover_instructions`] 从工作目录向上查找的最大层数（含工作目录本身）。
pub const MAX_INSTRUCTION_DEPTH: usize = 8;

/// 角色/人格段落的默认优先级。
pub const PRIORITY_PERSONA: u32 = 10;

/// 环境段落的默认优先级；保留给调用方自定义的稳定环境说明。
///
/// [`PromptBuilder::with_context`] 不再生成环境段落：工作目录与本地时间属于
/// 易变上下文，见 [`RuntimeContext`]。
pub const PRIORITY_ENVIRONMENT: u32 = 20;

/// 项目指令（AGENTS.md）段落的默认优先级。
pub const PRIORITY_INSTRUCTIONS: u32 = 30;

/// 调用方追加说明的默认优先级。
pub const PRIORITY_EXTRA: u32 = 90;

/// 组装系统提示所需的上下文。
///
/// [`PromptBuilder::with_context`] 只使用其中的 `persona` 与 `extra`：系统
/// 提示必须逐字节稳定，不能带上每轮都会变化的内容。`cwd` 与 `now` 字段为
/// 兼容既有调用方保留，不再写入系统提示；需要渲染它们时请改用
/// [`RuntimeContext`] 与 [`render_runtime_context`]。
#[derive(Debug, Clone, Copy)]
pub struct PromptContext<'a> {
    /// 当前工作目录；`with_context` 已不再使用它，见 [`RuntimeContext`]。
    pub cwd: &'a Path,
    /// 已换算到本地时区的当前时间；`with_context` 已不再使用它，见
    /// [`RuntimeContext`]。
    pub now: TimeParts,
    /// 可选的人格/角色设定。
    pub persona: Option<&'a str>,
    /// 调用方追加的说明，每条一段。
    pub extra: &'a [String],
}

/// 易变的运行时上下文：每轮都可能变化，因此不进入系统提示。
///
/// provider 按前缀缓存系统提示，系统提示每轮都变会让缓存整段失效。工作目录、
/// 本地时间这类内容由 [`render_runtime_context`] 渲染成独立文本，调用方把它
/// 放进用户消息（或紧随系统提示的易变段），不要塞进 [`PromptBuilder`]。
#[derive(Debug, Clone, Copy)]
pub struct RuntimeContext<'a> {
    /// 当前工作目录。
    pub cwd: &'a str,
    /// 已换算到本地时区的当前时间。
    pub now: TimeParts,
    /// 调用方追加的易变说明，每条一行；空白条目会被跳过。
    pub extra: &'a [String],
}

/// 系统提示中的一段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// 段落的稳定标识，用于去重/定位（例如 `"persona"`）。
    pub id: &'static str,
    /// 渲染时使用的 Markdown 小标题（如 `项目指令（AGENTS.md）`）。
    pub title: String,
    /// 段落正文。
    pub body: String,
    /// 排序键：越小越靠前。
    pub priority: u32,
}

/// 收集系统提示段落并按优先级渲染的构建器。
#[derive(Debug, Clone, Default)]
pub struct PromptBuilder {
    sections: Vec<Section>,
}

impl PromptBuilder {
    /// 创建一个空的构建器；[`PromptBuilder::render`] 会返回空串。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一个自定义段落。
    ///
    /// 标题由 `id` 推导：已知的英文 id（`persona` / `environment` /
    /// `instructions` / `extra`）映射到中文小标题，其余 id 原样作为标题，
    /// 因此也可以直接传入中文标题。
    #[must_use]
    pub fn section(mut self, id: &'static str, priority: u32, body: impl Into<String>) -> Self {
        self.sections.push(Section {
            id,
            title: title_for(id),
            body: body.into(),
            priority,
        });
        self
    }

    /// 读取一个指令文件（`AGENTS.md` / `AGENTS.MD`）。
    ///
    /// `path` 既可以是文件本身，也可以是包含 `AGENTS.md` 的目录。文件不存在、
    /// 读不到或内容为空时静默跳过；超过 [`MAX_INSTRUCTION_BYTES`] 的部分截断并
    /// 标注 `[truncated]`。
    #[must_use]
    pub fn instruction_file(mut self, path: &Path) -> Self {
        let file_path = if path.is_dir() {
            match find_instruction_file(path) {
                Some(found) => found,
                None => return self,
            }
        } else {
            path.to_path_buf()
        };
        if let Some(body) = read_instruction(&file_path) {
            self.sections.push(Section {
                id: "project-instructions",
                title: instruction_title(&file_path),
                body,
                priority: PRIORITY_INSTRUCTIONS,
            });
        }
        self
    }

    /// 从 `cwd` 向上逐层查找 `AGENTS.md`，最多 [`MAX_INSTRUCTION_DEPTH`] 层。
    ///
    /// 找到的文件按「根目录 → 工作目录」排列，每份独立成段（同一标题）；因此
    /// 越靠近工作目录的指令越靠后，模型看到的顺序与优先级的直觉一致。根目录
    /// 只要在层数限制内也会被读取。读不到的文件静默跳过，不产生错误。
    #[must_use]
    pub fn discover_instructions(mut self, cwd: &Path) -> Self {
        let mut found = Vec::new();
        let mut current = Some(cwd);
        let mut depth = 0;
        while let Some(dir) = current {
            if depth >= MAX_INSTRUCTION_DEPTH {
                break;
            }
            if let Some(path) = find_instruction_file(dir) {
                found.push(path);
            }
            current = dir.parent();
            depth += 1;
        }
        // 从工作目录向上收集，反转后即「根 → cwd」。
        found.reverse();

        let multiple = found.len() > 1;
        for path in found {
            if let Some(body) = read_instruction(&path) {
                let title = if multiple {
                    discovered_title(&path)
                } else {
                    "项目指令（AGENTS.md）".to_owned()
                };
                self.sections.push(Section {
                    id: "project-instructions",
                    title,
                    body,
                    priority: PRIORITY_INSTRUCTIONS,
                });
            }
        }
        self
    }

    /// 把 [`PromptContext`] 转成「角色定位」「补充说明」段落。
    ///
    /// 只登记稳定内容：人格设定与调用方追加的说明。工作目录、本地时间每轮都
    /// 可能变化，写进系统提示会打掉上游的前缀缓存，因此不再写入——改用
    /// [`render_runtime_context`] 单独渲染。`persona` 与 `extra` 都为空时
    /// 本方法不产生任何段落。
    #[must_use]
    pub fn with_context(mut self, ctx: &PromptContext<'_>) -> Self {
        if let Some(persona) = ctx.persona {
            let persona = persona.trim();
            if !persona.is_empty() {
                self.sections.push(Section {
                    id: "persona",
                    title: title_for("persona"),
                    body: persona.to_owned(),
                    priority: PRIORITY_PERSONA,
                });
            }
        }

        let extras: Vec<&str> = ctx
            .extra
            .iter()
            .map(|item| item.trim())
            .filter(|item| !item.is_empty())
            .collect();
        if !extras.is_empty() {
            self.sections.push(Section {
                id: "extra",
                title: title_for("extra"),
                body: extras.join("\n\n"),
                priority: PRIORITY_EXTRA,
            });
        }
        self
    }

    /// 按 `priority` 升序渲染；相同优先级保持登记顺序。
    ///
    /// 每段输出为 `## 标题` + 正文，段间空一行；正文为空的段落会被跳过，
    /// 因此空构建器返回空串。
    #[must_use]
    pub fn render(&self) -> String {
        let mut ordered: Vec<&Section> = self
            .sections
            .iter()
            .filter(|section| !section.body.trim().is_empty())
            .collect();
        ordered.sort_by_key(|section| section.priority);

        let mut output = String::new();
        for (index, section) in ordered.iter().enumerate() {
            if index > 0 {
                output.push_str("\n\n");
            }
            output.push_str("## ");
            output.push_str(&section.title);
            output.push('\n');
            output.push_str(section.body.trim_end());
        }
        output
    }
}

/// 生成「现在是 2026-12-02 22:30（周三）」形式的时间描述。
///
/// 这是易变内容，不再由 [`PromptBuilder::with_context`] 写入系统提示；本函数
/// 仅为兼容既有调用方保留。新代码请优先使用 [`render_runtime_context`]，它
/// 同时输出工作目录、本地时间与额外说明。
#[must_use]
pub fn time_context(now_ms: i64, tz_offset_minutes: i32) -> String {
    let now = TimeParts::from_unix_ms(now_ms, tz_offset_minutes);
    format!("现在是 {now}")
}

/// 渲染「易变运行时上下文」，固定格式（英文标签，值原样）：
///
/// ```text
/// Current working directory: D:\Code\deeprusting
/// Local time: 2026-12-13 16:25 (周六)
/// - 额外说明一
/// - 额外说明二
/// ```
///
/// `extra` 中每条非空说明占一行，空白条目跳过；没有额外说明时不输出 `-` 行。
/// 本函数不读取任何全局状态，相同输入产生逐字节相同的结果。
#[must_use]
pub fn render_runtime_context(ctx: &RuntimeContext<'_>) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(2 + ctx.extra.len());
    lines.push(format!("Current working directory: {}", ctx.cwd));
    lines.push(format!(
        "Local time: {:04}-{:02}-{:02} {:02}:{:02} ({})",
        ctx.now.year,
        ctx.now.month,
        ctx.now.day,
        ctx.now.hour,
        ctx.now.minute,
        ctx.now.weekday.as_chinese()
    ));
    for item in ctx.extra {
        let item = item.trim();
        if !item.is_empty() {
            lines.push(format!("- {item}"));
        }
    }
    lines.join("\n")
}

/// 已知段落 id 的中文标题映射；未知 id 原样作为标题。
fn title_for(id: &str) -> String {
    match id {
        "persona" => "角色定位".to_owned(),
        "environment" => "工作环境".to_owned(),
        "instructions" => "项目指令（AGENTS.md）".to_owned(),
        "extra" => "补充说明".to_owned(),
        other => other.to_owned(),
    }
}

/// 显式指令文件的标题：`AGENTS.md`（任意大小写）统一叫「项目指令（AGENTS.md）」。
fn instruction_title(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("AGENTS.md");
    if name.eq_ignore_ascii_case("agents.md") {
        "项目指令（AGENTS.md）".to_owned()
    } else {
        format!("项目指令（{name}）")
    }
}

/// 多份已发现指令的标题带上所在目录，避免渲染出无法区分的同名小标题。
fn discovered_title(path: &Path) -> String {
    match path.parent() {
        Some(dir) => format!("项目指令（AGENTS.md · {}）", dir.display()),
        None => "项目指令（AGENTS.md）".to_owned(),
    }
}

/// 在目录里找 `AGENTS.md`：先精确匹配两种常见大小写，再退回不区分大小写的目录扫描。
fn find_instruction_file(dir: &Path) -> Option<PathBuf> {
    for name in ["AGENTS.md", "AGENTS.MD"] {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let mut matches: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("agents.md"))
        })
        .collect();
    matches.sort();
    matches.into_iter().next()
}

/// 读取指令文件；读不到、内容为空时返回 `None`。
///
/// 最多读 [`MAX_INSTRUCTION_BYTES`] 字节。超长时在 UTF-8 字符边界处截断
/// （绝不切半个汉字），并在末尾追加 `[truncated]`。
fn read_instruction(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::with_capacity(MAX_INSTRUCTION_BYTES + 1);
    file.take((MAX_INSTRUCTION_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;

    let truncated = bytes.len() > MAX_INSTRUCTION_BYTES;
    if truncated {
        bytes.truncate(utf8_boundary(&bytes, MAX_INSTRUCTION_BYTES));
    }

    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(text.as_ref());
    let text = text.replace("\r\n", "\n");
    let body = text.trim_end().to_owned();
    if body.trim().is_empty() {
        return None;
    }

    if truncated {
        Some(format!("{body}\n\n[truncated]"))
    } else {
        Some(body)
    }
}

/// 返回不超过 `limit` 的最大 UTF-8 字符边界。
fn utf8_boundary(bytes: &[u8], limit: usize) -> usize {
    let mut end = limit.min(bytes.len());
    while end > 0 && end < bytes.len() && (bytes[end] & 0xc0) == 0x80 {
        end -= 1;
    }
    end
}
