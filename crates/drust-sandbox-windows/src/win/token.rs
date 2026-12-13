//! 受限令牌的构造。
//!
//! 受限令牌决定子进程能继承哪些权限；本模块只负责建令牌，具体启动在 `process`。

use std::ffi::c_void;
use std::ptr;

use windows_sys::Win32::Foundation::{LocalFree, HANDLE, HLOCAL};
use windows_sys::Win32::Security::Authorization::{SetEntriesInAclW, GRANT_ACCESS};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, GetTokenInformation, SetTokenInformation, TokenDefaultDacl, ACL,
    DISABLE_MAX_PRIVILEGE, LUA_TOKEN, SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE, TOKEN_QUERY, WRITE_RESTRICTED,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::win::acl::explicit_access;
use crate::win::handle::OwnedHandle;
use crate::win::sid::Sid;
use crate::win::util::win32_error;

use drust_sandbox::SandboxError;

/// 每条工作区 ACL 条目授予的写相关权限位（与 Python runner 保持一致）。
pub(crate) const GRANT_MASK: u32 = 1_114_454;

/// 通过令牌默认 DACL 授予的完全访问。
const FILE_ALL_ACCESS: u32 = 2_032_127;

/// 从当前进程令牌派生的受限令牌句柄。
pub(crate) struct RestrictedToken {
    handle: OwnedHandle,
}

impl RestrictedToken {
    /// 借用底层 handle。
    pub(crate) fn raw(&self) -> HANDLE {
        self.handle.raw()
    }
}

/// 从当前进程令牌创建一个 `WRITE_RESTRICTED` 受限令牌。
///
/// 限制 SID 是登录 SID、`Everyone`，以及可选的合成工作区 SID。`default_dacl_sid`
/// 通过令牌默认 DACL 拿到完全访问，使子进程创建的对象仍然可用。
///
/// # Errors
///
/// 打开令牌、创建受限令牌或改写默认 DACL 失败时返回 [`SandboxError::Io`]。
pub(crate) fn restricted(
    workspace_sid: Option<&Sid>,
    default_dacl_sid: &Sid,
) -> Result<RestrictedToken, SandboxError> {
    let mut raw_token: HANDLE = ptr::null_mut();
    let access = TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT;
    if unsafe { OpenProcessToken(GetCurrentProcess(), access, &mut raw_token) } == 0 {
        return Err(SandboxError::io(win32_error("OpenProcessToken")));
    }
    let process_token = OwnedHandle::new(raw_token)
        .ok_or_else(|| SandboxError::io("OpenProcessToken returned an unusable handle"))?;

    let mut restricting: Vec<Sid> = vec![Sid::logon(process_token.raw())?, Sid::world()?];
    if let Some(workspace) = workspace_sid {
        restricting.push(workspace.clone());
    }
    let entries: Vec<SID_AND_ATTRIBUTES> = restricting
        .iter()
        .map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid.as_ptr(),
            Attributes: 0,
        })
        .collect();

    let mut raw_restricted: HANDLE = ptr::null_mut();
    let flags = DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED;
    let ok = unsafe {
        CreateRestrictedToken(
            process_token.raw(),
            flags,
            0,
            ptr::null(),
            0,
            ptr::null(),
            entries.len() as u32,
            entries.as_ptr(),
            &mut raw_restricted,
        )
    };
    if ok == 0 {
        return Err(SandboxError::io(win32_error("CreateRestrictedToken")));
    }
    let handle = OwnedHandle::new(raw_restricted)
        .ok_or_else(|| SandboxError::io("CreateRestrictedToken returned an unusable handle"))?;

    grant_default_dacl(handle.raw(), default_dacl_sid)?;
    Ok(RestrictedToken { handle })
}

/// 把 `sid` 以完全文件访问权限加入令牌默认 DACL。
fn grant_default_dacl(token: HANDLE, sid: &Sid) -> Result<(), SandboxError> {
    // 先查所需字节数（第一次调用预期失败并写入 needed）。
    let mut needed = 0u32;
    let ok =
        unsafe { GetTokenInformation(token, TokenDefaultDacl, ptr::null_mut(), 0, &mut needed) };
    if ok != 0 || needed == 0 {
        return Err(SandboxError::io(win32_error(
            "GetTokenInformation(TOKEN_DEFAULT_DACL) size",
        )));
    }

    let mut buffer = vec![0u8; needed as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenDefaultDacl,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        unsafe {
            LocalFree(buffer.as_mut_ptr() as HLOCAL);
        }
        std::mem::forget(buffer);
        return Err(SandboxError::io(win32_error(
            "GetTokenInformation(TOKEN_DEFAULT_DACL)",
        )));
    }

    // 旧 DACL 指针指向 buffer 内部，必须在释放 buffer 前使用完。
    let old_dacl = unsafe {
        let info = &*(buffer.as_ptr() as *const TOKEN_DEFAULT_DACL);
        info.DefaultDacl
    };
    // 在旧 DACL 基础上追加一条 ACE，保留已有条目。
    let entry = explicit_access(sid, GRANT_ACCESS, FILE_ALL_ACCESS, 0);
    let mut new_dacl: *mut ACL = ptr::null_mut();
    let status = unsafe { SetEntriesInAclW(1, &entry, old_dacl, &mut new_dacl) };

    // 内存由 LocalFree 释放；Vec 不能再释放一次，所以手动 forget。
    unsafe {
        LocalFree(buffer.as_mut_ptr() as HLOCAL);
    }
    std::mem::forget(buffer);

    if status != 0 {
        return Err(SandboxError::io(format!(
            "SetEntriesInAclW: win32 error {status}"
        )));
    }

    let default_dacl = TOKEN_DEFAULT_DACL {
        DefaultDacl: new_dacl,
    };
    let ok = unsafe {
        SetTokenInformation(
            token,
            TokenDefaultDacl,
            &default_dacl as *const TOKEN_DEFAULT_DACL as *const c_void,
            std::mem::size_of::<TOKEN_DEFAULT_DACL>() as u32,
        )
    };
    unsafe {
        LocalFree(new_dacl as HLOCAL);
    }
    if ok == 0 {
        return Err(SandboxError::io(win32_error(
            "SetTokenInformation(TOKEN_DEFAULT_DACL)",
        )));
    }
    Ok(())
}
