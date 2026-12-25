//! Low-level OS helpers: monotonic clock, fd flags, pipes, C strings and FFI slices.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use crate::stdio::last_errno;
#[cfg(not(target_os = "linux"))]
use crate::sys::pipe;
use crate::sys::{
    CLOCK_MONOTONIC, EINVAL, ESRCH, F_DUPFD, F_DUPFD_CLOEXEC, F_GETFL, F_SETFD, F_SETFL,
    FD_CLOEXEC, FIRST_NON_STANDARD_FD, O_NONBLOCK, PATH_MAX, Timespec, clock_gettime, close, fcntl,
    free, malloc,
};
#[cfg(target_os = "linux")]
use crate::sys::{O_CLOEXEC, pipe2};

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

/// Create a pipe whose both ends carry `FD_CLOEXEC` and are numbered `>= 3`.
///
/// Linux uses `pipe2(O_CLOEXEC)` so the descriptors never exist without `FD_CLOEXEC`, even
/// while another thread forks. When the host runs with `stdin`/`stdout`/`stderr` closed, the
/// kernel may hand out descriptors `0..=2`; those are relocated so the child-side `dup2`
/// onto `0..=2` can neither clobber another pipe end nor be skipped (which would keep
/// `FD_CLOEXEC` and close the child's stdio on `exec`).
///
/// Returns the `errno` of the failing call on error; no descriptor is leaked.
pub(crate) fn make_pipe_cloexec() -> Result<[c_int; 2], c_int> {
    let mut pipe_descriptors = [-1 as c_int; 2];
    #[cfg(target_os = "linux")]
    let pipe_result = unsafe { pipe2(pipe_descriptors.as_mut_ptr(), O_CLOEXEC) };
    #[cfg(not(target_os = "linux"))]
    let pipe_result = unsafe { pipe(pipe_descriptors.as_mut_ptr()) };
    if pipe_result != 0 {
        return Err(last_errno());
    }
    #[cfg(not(target_os = "linux"))]
    {
        set_cloexec(pipe_descriptors[0]);
        set_cloexec(pipe_descriptors[1]);
    }
    let read_end = match relocate_above_standard_fds(pipe_descriptors[0]) {
        Ok(read_end) => read_end,
        Err(error_number) => {
            close_if_valid(pipe_descriptors[1]);
            return Err(error_number);
        }
    };
    let write_end = match relocate_above_standard_fds(pipe_descriptors[1]) {
        Ok(write_end) => write_end,
        Err(error_number) => {
            close_if_valid(read_end);
            return Err(error_number);
        }
    };
    Ok([read_end, write_end])
}

/// Duplicate `fd` onto the lowest free descriptor `>= minimum_fd` with `FD_CLOEXEC` set.
fn duplicate_cloexec_at_least(fd: c_int, minimum_fd: c_int) -> Result<c_int, c_int> {
    let duplicated_fd = unsafe { fcntl(fd, F_DUPFD_CLOEXEC, minimum_fd) };
    if duplicated_fd >= 0 {
        return Ok(duplicated_fd);
    }
    let error_number = last_errno();
    if error_number != EINVAL {
        return Err(error_number);
    }
    // Kernel/libc without `F_DUPFD_CLOEXEC`: non-atomic fallback.
    let duplicated_fd = unsafe { fcntl(fd, F_DUPFD, minimum_fd) };
    if duplicated_fd < 0 {
        return Err(last_errno());
    }
    set_cloexec(duplicated_fd);
    Ok(duplicated_fd)
}

/// Move a freshly opened close-on-exec `fd` out of `0..=2` (closing the original), so it can
/// never alias a standard descriptor that a child later `dup2`s onto. Descriptors already
/// `>= 3` are returned unchanged. On failure `fd` is closed and the `errno` returned.
pub(crate) fn relocate_above_standard_fds(fd: c_int) -> Result<c_int, c_int> {
    if fd >= FIRST_NON_STANDARD_FD {
        return Ok(fd);
    }
    let relocation = duplicate_cloexec_at_least(fd, FIRST_NON_STANDARD_FD);
    close_if_valid(fd);
    relocation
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdio::{read, write};
    use crate::sys::{F_GETFD, dup2};

    fn has_cloexec(fd: c_int) -> bool {
        let descriptor_flags = unsafe { fcntl(fd, F_GETFD) };
        descriptor_flags >= 0 && (descriptor_flags & FD_CLOEXEC) != 0
    }

    #[test]
    fn make_pipe_cloexec_sets_cloexec_and_keeps_fds_above_standard_range() {
        let pipe_descriptors = make_pipe_cloexec().expect("make_pipe_cloexec failed");
        assert!(pipe_descriptors[0] >= FIRST_NON_STANDARD_FD);
        assert!(pipe_descriptors[1] >= FIRST_NON_STANDARD_FD);
        assert_ne!(pipe_descriptors[0], pipe_descriptors[1]);
        assert!(has_cloexec(pipe_descriptors[0]));
        assert!(has_cloexec(pipe_descriptors[1]));

        // Already >= 3: relocate_above_standard_fds is an identity no-op preserving FD_CLOEXEC.
        assert_eq!(
            relocate_above_standard_fds(pipe_descriptors[0]),
            Ok(pipe_descriptors[0])
        );
        assert!(has_cloexec(pipe_descriptors[0]));

        close_if_valid(pipe_descriptors[0]);
        close_if_valid(pipe_descriptors[1]);
    }

    /// Runs in a dedicated child test process so closing `0..=2` cannot affect parallel tests.
    #[test]
    fn make_pipe_cloexec_relocates_when_standard_fds_are_closed() {
        const TEST_NAME: &str =
            "os::tests::make_pipe_cloexec_relocates_when_standard_fds_are_closed";
        if std::env::var_os("HR_OS_LOW_FD_CHILD").is_none() {
            let command_output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env("HR_OS_LOW_FD_CHILD", "1")
                .output()
                .unwrap();
            let stdout_text = String::from_utf8_lossy(&command_output.stdout);
            let stderr_text = String::from_utf8_lossy(&command_output.stderr);
            assert!(
                command_output.status.success() && stdout_text.contains("1 passed"),
                "stdout:\n{stdout_text}\nstderr:\n{stderr_text}"
            );
            return;
        }

        struct RestoreStandardFds {
            saved: [c_int; 3],
        }
        impl Drop for RestoreStandardFds {
            fn drop(&mut self) {
                for (target_fd, &saved_fd) in self.saved.iter().enumerate() {
                    if saved_fd >= 0 {
                        unsafe {
                            let _ = dup2(saved_fd, target_fd as c_int);
                            let _ = close(saved_fd);
                        }
                    }
                }
            }
        }

        let mut saved = [-1 as c_int; 3];
        for (standard_fd, slot) in saved.iter_mut().enumerate() {
            let duplicated = duplicate_cloexec_at_least(standard_fd as c_int, 16)
                .expect("failed to save standard fd");
            *slot = duplicated;
            close_if_valid(standard_fd as c_int);
        }
        let restore_guard = RestoreStandardFds { saved };

        // Confirm 0, 1, and 2 are all closed before creating a pipe.
        for standard_fd in 0..FIRST_NON_STANDARD_FD {
            assert!(unsafe { fcntl(standard_fd, F_GETFD) } < 0);
        }

        let pipe_descriptors = make_pipe_cloexec().expect("low-fd make_pipe_cloexec failed");
        let read_fd = pipe_descriptors[0];
        let write_fd = pipe_descriptors[1];

        assert!(
            read_fd >= FIRST_NON_STANDARD_FD,
            "read_fd={read_fd} collided with 0..=2"
        );
        assert!(
            write_fd >= FIRST_NON_STANDARD_FD,
            "write_fd={write_fd} collided with 0..=2"
        );
        assert_ne!(read_fd, write_fd);
        assert!(has_cloexec(read_fd));
        assert!(has_cloexec(write_fd));

        // 0, 1, and 2 must still be closed after relocation!
        for standard_fd in 0..FIRST_NON_STANDARD_FD {
            assert!(
                unsafe { fcntl(standard_fd, F_GETFD) } < 0,
                "standard fd {standard_fd} was left open after pipe relocation"
            );
        }

        // Verify the relocated pipe ends are still connected to each other.
        let payload = b"relocated-ok";
        let written = unsafe { write(write_fd, payload.as_ptr().cast::<c_void>(), payload.len()) };
        assert_eq!(written, payload.len() as isize);
        let mut received = [0u8; 16];
        let bytes_read = unsafe {
            read(
                read_fd,
                received.as_mut_ptr().cast::<c_void>(),
                received.len(),
            )
        };
        assert_eq!(bytes_read, payload.len() as isize);
        assert_eq!(&received[..payload.len()], payload);

        close_if_valid(read_fd);
        close_if_valid(write_fd);
        drop(restore_guard);
    }
}
