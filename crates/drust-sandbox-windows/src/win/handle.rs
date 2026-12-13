//! 原始 Win32 handle 的 RAII 包装。
//!
//! 所有句柄只在这一层关闭，避免重复 CloseHandle 或泄漏。

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

/// 独占所有权的 Win32 handle，Drop 时关闭。
#[derive(Debug)]
pub(crate) struct OwnedHandle(HANDLE);

impl OwnedHandle {
    /// 包装一个合法 handle；空指针或 `INVALID_HANDLE_VALUE` 时返回 `None`。
    pub(crate) fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle as isize == -1 {
            return None;
        }
        Some(Self(handle))
    }

    /// 借用底层 handle，生命周期不超过 `self`。
    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }

    /// 把裸 handle 交给后台线程，由接收方负责关闭。
    ///
    /// 故意跳过 Drop（`mem::forget`），否则交给线程前就被关闭了。
    pub(crate) fn into_raw(self) -> HANDLE {
        let handle = self.0;
        std::mem::forget(self);
        handle
    }
}

// 唯一关闭点：任何路径都不能让句柄泄漏。
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
