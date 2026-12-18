//! Low-level OS helpers: monotonic clock, fd flags, pipes, C strings and FFI slices.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use crate::sys::{
    CLOCK_MONOTONIC, ESRCH, F_GETFL, F_SETFD, F_SETFL, FD_CLOEXEC, O_NONBLOCK, PATH_MAX, Timespec,
    clock_gettime, close, fcntl, free, malloc, pipe,
};

#[inline]
pub(crate) fn now_ns() -> u64 {
    let mut timestamp = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { clock_gettime(CLOCK_MONOTONIC, &mut timestamp) } != 0 {
        return 0;
    }
    let seconds = if timestamp.tv_sec > 0 {
        timestamp.tv_sec as u64
    } else {
        0
    };
    let nanoseconds = if timestamp.tv_nsec > 0 {
        timestamp.tv_nsec as u64
    } else {
        0
    };
    seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(nanoseconds)
}

#[inline]
pub(crate) fn deadline_ns(timeout_milliseconds: u64) -> Option<u64> {
    if timeout_milliseconds == u64::MAX {
        return None;
    }
    let additional_nanoseconds = timeout_milliseconds.checked_mul(1_000_000)?;
    now_ns().checked_add(additional_nanoseconds)
}

#[inline]
pub(crate) fn set_cloexec(fd: c_int) {
    unsafe {
        let _ = fcntl(fd, F_SETFD, FD_CLOEXEC);
    }
}

#[inline]
pub(crate) fn set_nonblock(fd: c_int) {
    unsafe {
        let flags = fcntl(fd, F_GETFL);
        if flags >= 0 {
            let _ = fcntl(fd, F_SETFL, flags | O_NONBLOCK);
        }
    }
}

pub(crate) fn make_pipe_cloexec() -> Option<[c_int; 2]> {
    let mut pipe_descriptors = [-1 as c_int; 2];
    if unsafe { pipe(pipe_descriptors.as_mut_ptr()) } != 0 {
        return None;
    }
    set_cloexec(pipe_descriptors[0]);
    set_cloexec(pipe_descriptors[1]);
    Some(pipe_descriptors)
}

#[inline]
pub(crate) fn is_esrch(error_number: c_int) -> bool {
    error_number == ESRCH
}

/// Execute `callback` with a NUL-terminated copy of `bytes` (rejects embedded NULs).
/// Uses a stack buffer for paths <= 4095 bytes to avoid heap allocation.
pub(crate) fn with_cstr<R, F: FnOnce(*const c_char) -> R>(bytes: &[u8], callback: F) -> Option<R> {
    if bytes.contains(&0) {
        return None;
    }
    if bytes.len() < PATH_MAX {
        let mut stack_buffer = [0u8; PATH_MAX];
        stack_buffer[..bytes.len()].copy_from_slice(bytes);
        stack_buffer[bytes.len()] = 0;
        return Some(callback(stack_buffer.as_ptr().cast::<c_char>()));
    }
    let allocation_length = bytes.len().checked_add(1)?;
    let heap_buffer = unsafe { malloc(allocation_length).cast::<u8>() };
    if heap_buffer.is_null() {
        return None;
    }
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), heap_buffer, bytes.len());
        *heap_buffer.add(bytes.len()) = 0;
    }
    let result = callback(heap_buffer.cast::<c_char>());
    unsafe { free(heap_buffer.cast::<c_void>()) };
    Some(result)
}

pub(crate) unsafe fn bytes_in<'a>(pointer: *const u8, length: u64) -> Option<&'a [u8]> {
    if length == 0 {
        return Some(&[]);
    }
    if pointer.is_null() || length > usize::MAX as u64 {
        return None;
    }
    Some(unsafe { slice::from_raw_parts(pointer, length as usize) })
}

pub(crate) unsafe fn bytes_out<'a>(pointer: *mut u8, length: u64) -> Option<&'a mut [u8]> {
    if length == 0 {
        return Some(&mut []);
    }
    if pointer.is_null() || length > usize::MAX as u64 {
        return None;
    }
    Some(unsafe { slice::from_raw_parts_mut(pointer, length as usize) })
}

pub(crate) fn close_if_valid(fd: c_int) {
    if fd >= 0 {
        unsafe {
            let _ = close(fd);
        }
    }
}
