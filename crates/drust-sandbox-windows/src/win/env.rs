//! 子进程环境块的构造。
//!
//! 环境块必须是以双 NUL 结尾、按名字（大小写不敏感）排序的 UTF-16 序列，否则
//! `CreateProcess` 会拒绝或者让子进程拿到错乱的环境。

use windows_sys::Win32::System::Environment::{FreeEnvironmentStringsW, GetEnvironmentStringsW};

use crate::win::util::win32_error;

use drust_sandbox::SandboxError;

/// 从当前进程环境构造 UTF-16 环境块，并按大小写不敏感替换 `overrides` 中的条目。
///
/// # Errors
///
/// 读取当前进程环境失败时返回 [`SandboxError::Io`]。
pub(crate) fn environment_block(overrides: &[(String, String)]) -> Result<Vec<u16>, SandboxError> {
    let raw = unsafe { GetEnvironmentStringsW() };
    if raw.is_null() {
        return Err(SandboxError::io(win32_error("GetEnvironmentStringsW")));
    }

    let mut entries: Vec<(String, String)> = Vec::new();
    let mut cursor = raw;
    loop {
        let start = cursor;
        let mut length = 0usize;
        while unsafe { *cursor } != 0 {
            cursor = unsafe { cursor.add(1) };
            length += 1;
        }
        if length == 0 {
            break;
        }
        let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(start, length) });
        if let Some((name, value)) = text.split_once('=') {
            if !name.is_empty() {
                entries.push((name.to_owned(), value.to_owned()));
            } else {
                // 形如 `=C:=C:\` 的隐藏驱动器条目按原样往返。
                entries.push((String::new(), text[1..].to_owned()));
            }
        }
        cursor = unsafe { cursor.add(1) };
    }
    unsafe {
        FreeEnvironmentStringsW(raw);
    }

    // 覆盖项按大小写不敏感替换：Windows 环境变量名不区分大小写。
    for (name, value) in overrides {
        entries.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        entries.push((name.clone(), value.clone()));
    }
    // 环境块要求按名字排序（不区分大小写），这是 Win32 的硬性格式。
    entries.sort_by_key(|(name, _)| name.to_uppercase());

    let mut block: Vec<u16> = Vec::new();
    for (name, value) in &entries {
        block.extend(name.encode_utf16());
        block.push(u16::from(b'='));
        block.extend(value.encode_utf16());
        block.push(0);
    }
    block.push(0);
    // 末尾再压一个 0 形成双 NUL 终止符。
    Ok(block)
}
