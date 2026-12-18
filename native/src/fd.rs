//! Ref-counted owned file descriptor (zero std/alloc).

use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicU32, Ordering, fence};

use crate::sys::{close, free, malloc};

pub(crate) struct SharedFdInner {
    fd: c_int,
    reference_count: AtomicU32,
}

pub(crate) struct SharedFd {
    inner: *mut SharedFdInner,
}

impl SharedFd {
    pub(crate) fn new(fd: c_int) -> Option<Self> {
        let inner_pointer =
            unsafe { malloc(core::mem::size_of::<SharedFdInner>()).cast::<SharedFdInner>() };
        if inner_pointer.is_null() {
            unsafe {
                let _ = close(fd);
            }
            return None;
        }
        unsafe {
            inner_pointer.write(SharedFdInner {
                fd,
                reference_count: AtomicU32::new(1),
            });
        }
        Some(Self {
            inner: inner_pointer,
        })
    }

    #[inline]
    pub(crate) fn from_raw_slot(inner_pointer: *mut SharedFdInner) -> Option<Self> {
        if inner_pointer.is_null() {
            None
        } else {
            Some(Self {
                inner: inner_pointer,
            })
        }
    }

    #[inline]
    pub(crate) fn into_raw_slot(self) -> *mut SharedFdInner {
        let inner_pointer = self.inner;
        core::mem::forget(self);
        inner_pointer
    }

    #[inline]
    pub(crate) fn clone_from_slot(inner_pointer: *mut SharedFdInner) -> Option<Self> {
        if inner_pointer.is_null() {
            return None;
        }
        unsafe {
            (*inner_pointer)
                .reference_count
                .fetch_add(1, Ordering::Relaxed);
        }
        Some(Self {
            inner: inner_pointer,
        })
    }

    #[inline]
    pub(crate) fn raw(&self) -> c_int {
        unsafe { (*self.inner).fd }
    }
}

impl Clone for SharedFd {
    #[inline]
    fn clone(&self) -> Self {
        unsafe {
            (*self.inner)
                .reference_count
                .fetch_add(1, Ordering::Relaxed);
        }
        Self { inner: self.inner }
    }
}

impl Drop for SharedFd {
    fn drop(&mut self) {
        unsafe {
            if (*self.inner)
                .reference_count
                .fetch_sub(1, Ordering::Release)
                == 1
            {
                fence(Ordering::Acquire);
                let fd = (*self.inner).fd;
                free(self.inner.cast::<c_void>());
                if fd >= 0 {
                    let _ = close(fd);
                }
            }
        }
    }
}
