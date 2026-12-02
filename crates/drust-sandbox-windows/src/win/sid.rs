//! SID construction and copying helpers.

use std::ffi::c_void;
use std::path::Path;

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::{
    CopySid, CreateWellKnownSid, GetLengthSid, GetTokenInformation, TokenGroups, WinWorldSid,
    SECURITY_MAX_SID_SIZE, TOKEN_GROUPS,
};
use windows_sys::Win32::System::SystemServices::SE_GROUP_LOGON_ID;

use crate::win::util::{wide, win32_error};

use drust_sandbox::SandboxError;

/// An owned copy of a Windows security identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sid {
    bytes: Vec<u8>,
}

impl Sid {
    /// Parse a string SID such as `S-1-4-1-2`.
    pub(crate) fn from_string(text: &str) -> Result<Self, SandboxError> {
        let buffer = wide(text);
        let mut raw: *mut c_void = std::ptr::null_mut();
        if unsafe { ConvertStringSidToSidW(buffer.as_ptr(), &mut raw) } == 0 {
            return Err(SandboxError::io(win32_error("ConvertStringSidToSidW")));
        }
        let sid = Self::copy_from_raw(raw);
        unsafe {
            LocalFree(raw as HLOCAL);
        }
        sid
    }

    /// The well-known `Everyone` SID.
    pub(crate) fn world() -> Result<Self, SandboxError> {
        let mut buffer = vec![0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut length = SECURITY_MAX_SID_SIZE;
        let ok = unsafe {
            CreateWellKnownSid(
                WinWorldSid,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut length,
            )
        };
        if ok == 0 {
            return Err(SandboxError::io(win32_error("CreateWellKnownSid")));
        }
        buffer.truncate(length as usize);
        Ok(Self { bytes: buffer })
    }

    /// Copy the logon SID out of a process token.
    pub(crate) fn logon(
        token: windows_sys::Win32::Foundation::HANDLE,
    ) -> Result<Self, SandboxError> {
        let mut needed = 0u32;
        let ok = unsafe {
            GetTokenInformation(token, TokenGroups, std::ptr::null_mut(), 0, &mut needed)
        };
        if ok != 0 || needed == 0 {
            return Err(SandboxError::io(win32_error(
                "GetTokenInformation(TOKEN_GROUPS) size",
            )));
        }

        let mut buffer = vec![0u8; needed as usize];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenGroups,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(SandboxError::io(win32_error(
                "GetTokenInformation(TOKEN_GROUPS)",
            )));
        }

        let group_count = unsafe { std::ptr::read_unaligned(buffer.as_ptr() as *const u32) };
        let groups_offset = std::mem::offset_of!(TOKEN_GROUPS, Groups);
        let entry_size = std::mem::size_of::<windows_sys::Win32::Security::SID_AND_ATTRIBUTES>();
        let base = buffer.as_ptr();

        let mut found = None;
        for index in 0..group_count as usize {
            let entry = unsafe {
                &*((base.add(groups_offset + index * entry_size))
                    as *const windows_sys::Win32::Security::SID_AND_ATTRIBUTES)
            };
            if entry.Attributes & (SE_GROUP_LOGON_ID as u32) != 0 {
                found = Some(Self::copy_from_raw(entry.Sid));
                break;
            }
        }

        unsafe {
            LocalFree(buffer.as_mut_ptr() as HLOCAL);
        }
        std::mem::forget(buffer);

        match found {
            Some(sid) => sid,
            None => Err(SandboxError::io("token has no logon SID")),
        }
    }

    /// Derive the synthetic workspace write SID, exactly like the Python runner.
    ///
    /// `S-1-4-<a>-<b>` where `a` and `b` come from the first two little-endian
    /// `u32` words of `sha256(canonical root)`, each reduced into
    /// `1..=2^30-1`.
    pub(crate) fn workspace_write(root: &Path) -> Result<Self, SandboxError> {
        let canonical = std::fs::canonicalize(root).map_err(|error| {
            SandboxError::io(format!("workspace root {}: {error}", root.display()))
        })?;
        let digest: [u8; 32] = Sha256::digest(canonical.to_string_lossy().as_bytes()).into();
        let ceiling = (1u32 << 30) - 1;
        let first = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]) % ceiling + 1;
        let second = u32::from_le_bytes([digest[4], digest[5], digest[6], digest[7]]) % ceiling + 1;
        Self::from_string(&format!("S-1-4-{first}-{second}"))
    }

    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.bytes.as_ptr() as *mut c_void
    }

    fn copy_from_raw(raw: *mut c_void) -> Result<Self, SandboxError> {
        if raw.is_null() {
            return Err(SandboxError::io("null SID pointer"));
        }
        let length = unsafe { GetLengthSid(raw) } as usize;
        if length == 0 {
            return Err(SandboxError::io(win32_error("GetLengthSid")));
        }
        let mut bytes = vec![0u8; length];
        if unsafe { CopySid(length as u32, bytes.as_mut_ptr().cast(), raw) } == 0 {
            return Err(SandboxError::io(win32_error("CopySid")));
        }
        Ok(Self { bytes })
    }
}
