//! 细碎的 Win32 字符串与错误辅助函数。
//!
//! UTF-16 编码与 MSVC 参数引用规则集中在这里，避免各处各写一份。

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::GetLastError;

/// 把 `text` 编码成以 NUL 结尾的 UTF-16 缓冲。
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 把路径编码成以 NUL 结尾的 UTF-16 缓冲。
pub(crate) fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// 把调用线程最近的 Win32 错误渲染成带上下文的字符串。
pub(crate) fn win32_error(context: &str) -> String {
    let code = unsafe { GetLastError() };
    format!("{context}: win32 error {code}")
}

/// 按 MSVC 运行时命令行规则给单个参数加引号。
///
/// 引号前的反斜杠要加倍，末尾的反斜杠在收尾引号前也要加倍——这是 MSVC 解析规则的核心。
fn quote_argument(argument: &str) -> String {
    if !argument.is_empty() && !argument.chars().any(|c| matches!(c, ' ' | '\t' | '"')) {
        return argument.to_owned();
    }

    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for character in argument.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                quoted.push_str(&"\\".repeat(backslashes));
                quoted.push(character);
                backslashes = 0;
            }
        }
    }
    quoted.push_str(&"\\".repeat(backslashes * 2));
    quoted.push('"');
    quoted
}

/// 构造交给 `CreateProcessAsUserW` 的可变 UTF-16 命令行。
pub(crate) fn command_line(program: &str, args: &[String]) -> Vec<u16> {
    let mut text = quote_argument(program);
    for argument in args {
        text.push(' ');
        text.push_str(&quote_argument(argument));
    }
    wide(&text)
}
