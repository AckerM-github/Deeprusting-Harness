//! DACL editing that keeps the existing access control entries intact.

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

/// Build one explicit ACE for `sid`.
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

/// Add (or, with `REVOKE_ACCESS`, remove) one ACE for `sid` on `path`.
///
/// The existing DACL is passed back into `SetEntriesInAclW`, so unrelated
/// entries are preserved; the new ACE inherits to child containers and objects.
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
