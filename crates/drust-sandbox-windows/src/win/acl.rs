//! DACL 编辑：在不破坏既有 ACE 的前提下增删条目。
//!
//! 所有由 `LocalAlloc` 出来的内存都显式 `LocalFree`，不能交给 Rust 的 Drop。

use std::path::Path;

use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, ACCESS_MODE, EXPLICIT_ACCESS_W,
    GRANT_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
};

use crate::win::sid::Sid;
use crate::win::util::wide_path;

use drust_sandbox::SandboxError;

/// 为 `sid` 构造一条显式 ACE。
pub(crate) fn explicit_access(
    sid: &Sid,
    mode: ACCESS_MODE,
    mask: u32,
    inheritance: u32,
) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: mask,
        grfAccessMode: mode,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sid.as_ptr() as *mut u16,
        },
    }
}

/// 在 `path` 上为 `sid` 添加（或按 `REVOKE_ACCESS` 移除）一条 ACE。
///
/// 旧 DACL 会回传给 `SetEntriesInAclW`，因此无关条目被保留；新增的 ACE 继承到
/// 子容器与子对象。
///
/// # Errors
///
/// 读取或设置安全信息失败时返回 [`SandboxError::Io`]。
pub(crate) fn set_dir_ace(
    path: &Path,
    sid: &Sid,
    mode: ACCESS_MODE,
    mask: u32,
) -> Result<(), SandboxError> {
    let wide = wide_path(path);
    let mut old_dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();

    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut old_dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(SandboxError::io(format!(
            "GetNamedSecurityInfoW({}): win32 error {status}",
            path.display()
        )));
    }

    // 只有授予才需要继承位；撤销单条 ACE 时不应改变继承设置。
    let inheritance = if mode == GRANT_ACCESS {
        SUB_CONTAINERS_AND_OBJECTS_INHERIT
    } else {
        0
    };
    let entry = explicit_access(sid, mode, mask, inheritance);

    let mut new_dacl: *mut ACL = std::ptr::null_mut();
    let status = unsafe { SetEntriesInAclW(1, &entry, old_dacl, &mut new_dacl) };
    if status != ERROR_SUCCESS {
        unsafe {
            LocalFree(descriptor as HLOCAL);
        }
        return Err(SandboxError::io(format!(
            "SetEntriesInAclW({}): win32 error {status}",
            path.display()
        )));
    }

    let status = unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            new_dacl,
            std::ptr::null_mut(),
        )
    };

    // SetEntriesInAclW 分配的新 DACL 与安全描述符都由我们负责释放；
    // SetNamedSecurityInfoW 只复制内容，不接管内存。
    unsafe {
        LocalFree(new_dacl as HLOCAL);
        LocalFree(descriptor as HLOCAL);
    }

    if status != ERROR_SUCCESS {
        return Err(SandboxError::io(format!(
            "SetNamedSecurityInfoW({}): win32 error {status}",
            path.display()
        )));
    }
    Ok(())
}
