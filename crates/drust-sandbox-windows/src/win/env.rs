//! Child environment block construction.

use windows_sys::Win32::System::Environment::{FreeEnvironmentStringsW, GetEnvironmentStringsW};

use crate::win::util::win32_error;

use drust_sandbox::SandboxError;

/// Build a UTF-16 environment block from the current process environment,
/// replacing (case-insensitively) the entries listed in `overrides`.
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
                // Hidden drive entries such as `=C:=C:\` round-trip as-is.
                entries.push((String::new(), text[1..].to_owned()));
            }
        }
        cursor = unsafe { cursor.add(1) };
    }
    unsafe {
        FreeEnvironmentStringsW(raw);
    }

    for (name, value) in overrides {
        entries.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        entries.push((name.clone(), value.clone()));
    }
    entries.sort_by_key(|(name, _)| name.to_uppercase());

    let mut block: Vec<u16> = Vec::new();
    for (name, value) in &entries {
        block.extend(name.encode_utf16());
        block.push(u16::from(b'='));
        block.extend(value.encode_utf16());
        block.push(0);
    }
    block.push(0);
    Ok(block)
}
