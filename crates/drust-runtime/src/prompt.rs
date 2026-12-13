//! 默认系统提示与每轮上下文。
//!
//! 这两段渲染原先写在 `drust-headless::run` 里；搬到这里后，prompt 插件在
//! 装配阶段就准备好最终字符串，装配完成后提示词不会再变。

use std::path::Path;

use drust_core::now_ms;
use drust_prompt::{
    render_runtime_context, PromptBuilder, PromptContext, RuntimeContext, TimeParts,
};

use crate::tz::local_offset_minutes;

/// 默认人格：调用方没有给系统提示时使用。
pub const DEFAULT_PERSONA: &str = concat!(
    "你是 DeepRusting，一个用 Rust 写的编码 agent。",
    "你可以读文件、改文件、列目录、跑命令。",
    "先看清事实再动手；改完要验证；不确定就说不确定。",
);

/// 渲染默认系统提示：人格，加上从工作目录向上找到的每一个 `AGENTS.md`。
///
/// 不放任何易变信息（cwd、时钟）进来，这样系统提示逐字节稳定，provider 可以
/// 跨轮复用 prompt cache。
pub fn default_system(cwd: &Path) -> String {
    let now = now_ms();
    let tz = local_offset_minutes();
    let context = PromptContext {
        cwd,
        now: TimeParts::from_unix_ms(now, tz),
        persona: Some(DEFAULT_PERSONA),
        extra: &[],
    };
    PromptBuilder::new()
        .with_context(&context)
        .discover_instructions(cwd)
        .render()
}

/// 渲染每轮附加上下文：工作目录与本地时间。
///
/// 它被挂在最新一条用户消息上，而不是系统提示里，原因同上：系统提示要保持
/// 逐字节稳定。
pub fn default_turn_context(cwd: &Path) -> String {
    let cwd_text = cwd.display().to_string();
    let now = TimeParts::from_unix_ms(now_ms(), local_offset_minutes());
    render_runtime_context(&RuntimeContext {
        cwd: &cwd_text,
        now,
        extra: &[],
    })
}
