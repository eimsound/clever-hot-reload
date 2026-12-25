//! Minimal `core`-only unbuffered POSIX stdio primitives for Clever Workers (`hr_stdio_read`, `hr_stdio_write`).

use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, Ordering};

// Mirrored by `src/status/status.clvr` (checked by `crate::parity` tests in `hr_proc`).
pub(crate) const HR_ERR: u64 = u64::MAX;
pub(crate) const HR_BROKEN: u64 = u64::MAX - 2;

pub(crate) const POLLIN: i16 = 0x0001;
pub(crate) const POLLOUT: i16 = 0x0004;
pub(crate) const POLLERR: i16 = 0x0008;
pub(crate) const POLLHUP: i16 = 0x0010;
pub(crate) const POLLNVAL: i16 = 0x0020;

pub(crate) const SIGPIPE_OS: c_int = 13;
pub(crate) const SIG_IGN_VAL: usize = 1;

pub(crate) const EINTR: c_int = 4;
#[cfg(target_os = "linux")]
pub(crate) const EAGAIN: c_int = 11;
#[cfg(target_os = "macos")]
pub(crate) const EAGAIN: c_int = 35;
pub(crate) const EPIPE: c_int = 32;

#[repr(C)]
pub(crate) struct PollFd {
    pub(crate) fd: c_int,
    pub(crate) events: i16,
    pub(crate) revents: i16,
}

/// POSIX `nfds_t`: `unsigned long` on Linux (glibc and musl), `u32` (`unsigned int`) on macOS.
#[cfg(target_os = "linux")]
#[allow(non_camel_case_types)]
pub(crate) type nfds_t = core::ffi::c_ulong;
#[cfg(target_os = "macos")]
#[allow(non_camel_case_types)]
pub(crate) type nfds_t = u32;

unsafe extern "C" {
    pub(crate) fn poll(fds: *mut PollFd, nfds: nfds_t, timeout: c_int) -> c_int;
    pub(crate) fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    pub(crate) fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    pub(crate) fn signal(sig: c_int, handler: usize) -> usize;
    #[cfg(target_os = "linux")]
    fn __errno_location() -> *mut c_int;
    #[cfg(target_os = "macos")]
    fn __error() -> *mut c_int;
}

static SIGPIPE_IGNORED: AtomicBool = AtomicBool::new(false);

#[inline]
pub(crate) fn ignore_sigpipe() {
    if !SIGPIPE_IGNORED.swap(true, Ordering::Relaxed) {
        unsafe {
            let _ = signal(SIGPIPE_OS, SIG_IGN_VAL);
        }
    }
}

#[inline]
pub(crate) fn last_errno() -> c_int {
    #[cfg(target_os = "linux")]
    unsafe {
        *__errno_location()
    }
    #[cfg(target_os = "macos")]
    unsafe {
        *__error()
    }
}

#[inline]
pub(crate) fn is_eagain(error_number: c_int) -> bool {
    error_number == EAGAIN
}

/// # Safety
/// `pointer` must be null or valid for reads of `length` bytes for the duration of the call.
pub(crate) unsafe fn write_all_fd(fd: c_int, pointer: *const u8, length: u64) -> u64 {
    ignore_sigpipe();
    if length == 0 {
        return 0;
    }
    if pointer.is_null() || length > usize::MAX as u64 {
        return HR_ERR;
    }
    let total_bytes = length as usize;
    let mut offset = 0usize;
    while offset < total_bytes {
        let bytes_written = unsafe {
            write(
                fd,
                pointer.add(offset).cast::<c_void>(),
                total_bytes - offset,
            )
        };
        if bytes_written > 0 {
            offset += bytes_written as usize;
            continue;
        }
        if bytes_written == 0 {
            return HR_BROKEN;
        }
        let error_number = last_errno();
        if error_number == EINTR {
            continue;
        }
        if error_number == EPIPE {
            return HR_BROKEN;
        }
        if is_eagain(error_number) {
            let mut poll_fd = PollFd {
                fd,
                events: POLLOUT,
                revents: 0,
            };
            let poll_result = unsafe { poll(&mut poll_fd, 1, 5000) };
            if poll_result > 0 {
                if (poll_fd.revents & (POLLERR | POLLHUP | POLLNVAL)) != 0 {
                    return HR_BROKEN;
                }
                continue;
            }
            if poll_result < 0 && last_errno() == EINTR {
                continue;
            }
        }
        return HR_ERR;
    }
    offset as u64
}

/// # Safety
/// `buffer_pointer` must be null or valid for writes of `buffer_length` bytes that nothing else accesses
/// for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_stdio_read(buffer_pointer: *mut u8, buffer_length: u64) -> u64 {
    ignore_sigpipe();
    if buffer_length == 0 {
        return 0;
    }
    if buffer_pointer.is_null() || buffer_length > usize::MAX as u64 {
        return HR_ERR;
    }
    let byte_count = buffer_length as usize;
    loop {
        let bytes_read = unsafe { read(0, buffer_pointer.cast::<c_void>(), byte_count) };
        if bytes_read >= 0 {
            return bytes_read as u64;
        }
        let error_number = last_errno();
        if error_number == EINTR {
            continue;
        }
        if is_eagain(error_number) {
            let mut poll_fd = PollFd {
                fd: 0,
                events: POLLIN,
                revents: 0,
            };
            let poll_result = unsafe { poll(&mut poll_fd, 1, -1) };
            if poll_result > 0 {
                if (poll_fd.revents & POLLNVAL) != 0 {
                    return HR_ERR;
                }
                continue;
            }
            if poll_result < 0 && last_errno() == EINTR {
                continue;
            }
        }
        return HR_ERR;
    }
}

/// # Safety
/// `source_pointer` must be null or valid for reads of `source_length` bytes for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_stdio_write(source_pointer: *const u8, source_length: u64) -> u64 {
    unsafe { write_all_fd(1, source_pointer, source_length) }
}
