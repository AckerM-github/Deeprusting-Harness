//! SID 的构造与拷贝工具。
//!
//! 本模块只产生/复制 SID 字节；授予 ACL、创建令牌的用法在 `acl` 与 `token`。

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

/// 一份自持有的 Windows 安全标识符（SID）副本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sid {
    bytes: Vec<u8>,
}

impl Sid {
    /// 解析字符串 SID，例如 `S-1-4-1-2`。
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

    /// 众所周知的 `Everyone` SID。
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

    /// 从进程令牌中取出登录 SID。
    pub(crate) fn logon(
        token: windows_sys::Win32::Foundation::HANDLE,
    ) -> Result<Self, SandboxError> {
        // TOKEN_GROUPS 是变长结构：先查所需字节数（预期失败并设置 needed）。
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

        // Groups 数组不能按固定偏移读，只能按 offset_of!(TOKEN_GROUPS, Groups) 计算。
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

        // 内存由 LocalFree 释放；Vec 不能再释放一次，所以手动 forget。
        unsafe {
            LocalFree(buffer.as_mut_ptr() as HLOCAL);
        }
        std::mem::forget(buffer);

        match found {
            Some(sid) => sid,
            None => Err(SandboxError::io("token has no logon SID")),
        }
    }

    /// 派生合成的工作区写 SID，算法与 Python runner 完全一致。
    ///
    /// 形如 `S-1-4-<a>-<b>`，其中 `a`、`b` 取自 `sha256(canonical root)` 的前两个
    /// 小端 `u32` 字，各自压缩到 `1..=2^30-1`。
    ///
    /// # Errors
    ///
    /// 根目录无法规范化或 SID 无法解析时返回 [`SandboxError::Io`]。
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

    /// 指向 SID 字节的裸指针，仅在下一次修改前有效。
    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.bytes.as_ptr() as *mut c_void
    }

    /// 从裸 SID 拷贝出一份自有字节；空指针或长度非法时返回错误。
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
