//! RAII wrapper around raw Win32 handles.

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

#[derive(Debug)]
pub(crate) struct OwnedHandle(HANDLE);

impl OwnedHandle {
    pub(crate) fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle as isize == -1 {
            return None;
        }
        Some(Self(handle))
    }

    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }

    /// Hand the raw handle to a background thread; the receiver owns it.
    pub(crate) fn into_raw(self) -> HANDLE {
        let handle = self.0;
        std::mem::forget(self);
        handle
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
