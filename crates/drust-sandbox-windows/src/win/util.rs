//! Small Win32 string and error helpers.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::GetLastError;

/// Encode `text` as a NUL-terminated UTF-16 buffer.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Encode a path as a NUL-terminated UTF-16 buffer.
pub(crate) fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Render the calling thread's last Win32 error with some context.
pub(crate) fn win32_error(context: &str) -> String {
    let code = unsafe { GetLastError() };
    format!("{context}: win32 error {code}")
}

/// Quote one argument following the MSVC runtime command-line rules.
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

/// Build the mutable UTF-16 command line handed to `CreateProcessAsUserW`.
pub(crate) fn command_line(program: &str, args: &[String]) -> Vec<u16> {
    let mut text = quote_argument(program);
    for argument in args {
        text.push(' ');
        text.push_str(&quote_argument(argument));
    }
    wide(&text)
}
