//! Binary pipe I/O on child stdio, plus host stdout/stderr write and stdin poll/read.

use core::ffi::{c_int, c_void};

use crate::fd::SharedFd;
use crate::os::{bytes_in, bytes_out, deadline_ns, now_ns};
use crate::proc::{lookup_slot, with_procs};
use crate::stdio::{
    EINTR, EPIPE, POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT, PollFd, ignore_sigpipe, is_eagain,
    last_errno, poll, read, write, write_all_fd,
};
use crate::sys::{
    HR_BROKEN, HR_ERR, HR_INTR, HR_PIPE_STDERR, HR_PIPE_STDOUT, HR_POLL_STDERR, HR_POLL_STDIN,
    HR_TIMEOUT,
};

enum WaitOutcome {
    Ready(i16),
    Timeout,
    Interrupted,
    Error,
}

fn wait_fd(fd: c_int, events: i16, timeout_milliseconds: u64) -> WaitOutcome {
    // One poll, no retry: EINTR is reported so callers can check for shutdown signals.
    let poll_timeout_milliseconds: c_int = if timeout_milliseconds == u64::MAX {
        -1
    } else {
        timeout_milliseconds.min(c_int::MAX as u64) as c_int
    };
    let mut poll_fd = PollFd {
        fd,
        events,
        revents: 0,
    };
    let poll_result = unsafe { poll(&mut poll_fd, 1, poll_timeout_milliseconds) };
    if poll_result < 0 {
        return if last_errno() == EINTR {
            WaitOutcome::Interrupted
        } else {
            WaitOutcome::Error
        };
    }
    if poll_result == 0 {
        return WaitOutcome::Timeout;
    }
    WaitOutcome::Ready(poll_fd.revents)
}

/// Poll both child stdout and stderr simultaneously.
/// Returns bitmask: bit 0 (1) = stdout readable/EOF, bit 1 (2) = stderr readable/EOF,
/// 0 = timed out, HR_INTR = interrupted by signal, HR_ERR = invalid handle/error.
#[unsafe(no_mangle)]
pub extern "C" fn hr_pipe_poll_out_err(handle: u64, timeout_milliseconds: u64) -> u64 {
    let pair = with_procs(|table| {
        let slot = lookup_slot(table, handle)?;
        Some((
            SharedFd::clone_from_slot(slot.standard_output),
            SharedFd::clone_from_slot(slot.standard_error),
        ))
    });
    let Some((standard_output_fd, standard_error_fd)) = pair else {
        return HR_ERR;
    };

    let mut poll_fd_pair = [
        PollFd {
            fd: standard_output_fd
                .as_ref()
                .map(|shared_fd| shared_fd.raw())
                .unwrap_or(-1),
            events: POLLIN,
            revents: 0,
        },
        PollFd {
            fd: standard_error_fd
                .as_ref()
                .map(|shared_fd| shared_fd.raw())
                .unwrap_or(-1),
            events: POLLIN,
            revents: 0,
        },
    ];
    if poll_fd_pair[0].fd < 0 && poll_fd_pair[1].fd < 0 {
        return HR_PIPE_STDOUT; // both closed -> let caller read EOF
    }
    let poll_timeout_milliseconds: c_int = if timeout_milliseconds == u64::MAX {
        -1
    } else {
        timeout_milliseconds.min(c_int::MAX as u64) as c_int
    };
    let poll_result = unsafe { poll(poll_fd_pair.as_mut_ptr(), 2, poll_timeout_milliseconds) };
    if poll_result < 0 {
        return if last_errno() == EINTR {
            HR_INTR
        } else {
            HR_ERR
        };
    }
    if poll_result == 0 {
        return 0;
    }
    let mut mask = 0u64;
    if poll_fd_pair[0].revents != 0 {
        mask |= HR_PIPE_STDOUT;
    }
    if poll_fd_pair[1].revents != 0 {
        mask |= HR_PIPE_STDERR;
    }
    mask
}

fn poll_stdin_and_stderr_fds(
    standard_input_fd: c_int,
    standard_error_fd: c_int,
    timeout_milliseconds: u64,
) -> u64 {
    let mut poll_fd_pair = [
        PollFd {
            fd: standard_input_fd,
            events: POLLIN,
            revents: 0,
        },
        PollFd {
            fd: standard_error_fd,
            events: POLLIN,
            revents: 0,
        },
    ];
    let poll_timeout_milliseconds: c_int = if timeout_milliseconds == u64::MAX {
        -1
    } else {
        timeout_milliseconds.min(c_int::MAX as u64) as c_int
    };
    let poll_result = unsafe { poll(poll_fd_pair.as_mut_ptr(), 2, poll_timeout_milliseconds) };
    if poll_result < 0 {
        return if last_errno() == EINTR {
            HR_INTR
        } else {
            HR_ERR
        };
    }
    if poll_result == 0 {
        return 0;
    }
    if (poll_fd_pair[0].revents & POLLNVAL) != 0 {
        return HR_ERR;
    }
    let mut mask = 0u64;
    if poll_fd_pair[0].revents != 0 {
        mask |= HR_POLL_STDIN;
    }
    if poll_fd_pair[1].revents != 0 {
        mask |= HR_POLL_STDERR;
    }
    mask
}

fn poll_stdin_and_handle_stderr(
    standard_input_fd: c_int,
    handle: u64,
    timeout_milliseconds: u64,
) -> u64 {
    let standard_error_fd = if handle == 0 {
        None
    } else {
        let lookup = with_procs(|table| {
            let slot = lookup_slot(table, handle)?;
            Some(SharedFd::clone_from_slot(slot.standard_error))
        });
        match lookup {
            Some(optional_fd) => optional_fd,
            None => return HR_ERR,
        }
    };
    let raw_standard_error_fd = standard_error_fd
        .as_ref()
        .map(|shared_fd| shared_fd.raw())
        .unwrap_or(-1);
    poll_stdin_and_stderr_fds(
        standard_input_fd,
        raw_standard_error_fd,
        timeout_milliseconds,
    )
}

/// Poll host stdin (fd 0) and a child process's stderr pipe simultaneously.
///
/// When `handle == 0`, polls host stdin (fd 0) alone.
/// When `handle != 0`, resolves the child's stderr pipe (or skips it with fd = -1 if already closed);
/// an invalid or freed non-zero `handle` returns `HR_ERR`.
///
/// Return value (u64 bitmask / status sentinel):
///   - `0`: timed out (neither stdin nor worker stderr became ready)
///   - bit 0 (`1`): host stdin (fd 0) is readable / EOF / error
///   - bit 1 (`2`): worker stderr pipe is readable / EOF / error
///   - `3` (`1 | 2`): both stdin and worker stderr are ready
///   - `HR_INTR` (`u64::MAX - 4`): interrupted by a signal (`EINTR`)
///   - `HR_ERR` (`u64::MAX`): invalid non-zero handle, `POLLNVAL` on stdin, or poll error
#[unsafe(no_mangle)]
pub extern "C" fn hr_poll_stdin_and_stderr(handle: u64, timeout_milliseconds: u64) -> u64 {
    poll_stdin_and_handle_stderr(0, handle, timeout_milliseconds)
}

/// # Safety
/// `buffer_pointer` must be null or point to `buffer_length` initialized, writable bytes that nothing else accesses
/// for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_pipe_read(
    handle: u64,
    which: u64,
    buffer_pointer: *mut u8,
    buffer_length: u64,
    timeout_milliseconds: u64,
) -> u64 {
    let Some(buffer) = (unsafe { bytes_out(buffer_pointer, buffer_length) }) else {
        return HR_ERR;
    };
    if buffer.is_empty() {
        return HR_ERR;
    }

    let shared_fd_lookup = with_procs(|table| {
        let slot = lookup_slot(table, handle)?;
        match which {
            HR_PIPE_STDOUT => Some(SharedFd::clone_from_slot(slot.standard_output)),
            HR_PIPE_STDERR => Some(SharedFd::clone_from_slot(slot.standard_error)),
            _ => None,
        }
    });
    let Some(optional_fd) = shared_fd_lookup else {
        return HR_ERR;
    };
    let Some(owned_fd) = optional_fd else {
        return 0; // closed -> EOF
    };
    let fd = owned_fd.raw();

    let deadline_nanoseconds = if timeout_milliseconds == 0 {
        None
    } else {
        deadline_ns(timeout_milliseconds)
    };

    loop {
        let bytes_read = unsafe { read(fd, buffer.as_mut_ptr().cast::<c_void>(), buffer.len()) };
        if bytes_read > 0 {
            return bytes_read as u64;
        }
        if bytes_read == 0 {
            let removed = with_procs(|table| {
                let slot = lookup_slot(table, handle)?;
                match which {
                    HR_PIPE_STDOUT => slot.take_stdout(),
                    HR_PIPE_STDERR => slot.take_stderr(),
                    _ => None,
                }
            });
            drop(removed);
            return 0;
        }
        let error_number = last_errno();
        if error_number == EINTR {
            return HR_INTR;
        }
        if !is_eagain(error_number) {
            return HR_ERR;
        }
        if timeout_milliseconds == 0 {
            return HR_TIMEOUT;
        }
        let wait_milliseconds = match deadline_nanoseconds {
            None => u64::MAX,
            Some(deadline) => {
                let now = now_ns();
                if now >= deadline {
                    return HR_TIMEOUT;
                }
                (deadline - now).div_ceil(1_000_000)
            }
        };
        match wait_fd(fd, POLLIN, wait_milliseconds) {
            WaitOutcome::Error => return HR_ERR,
            WaitOutcome::Timeout => return HR_TIMEOUT,
            WaitOutcome::Interrupted => return HR_INTR,
            WaitOutcome::Ready(ready_events) if (ready_events & POLLNVAL) != 0 => return HR_ERR,
            WaitOutcome::Ready(_) => {}
        }
    }
}

/// # Safety
/// `source_pointer` must be null or valid for reads of `source_length` bytes for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_pipe_write(
    handle: u64,
    source_pointer: *const u8,
    source_length: u64,
    timeout_milliseconds: u64,
) -> u64 {
    ignore_sigpipe();
    if source_length == 0 {
        return 0;
    }
    let Some(source) = (unsafe { bytes_in(source_pointer, source_length) }) else {
        return HR_ERR;
    };

    let shared_fd_lookup = with_procs(|table| {
        let slot = lookup_slot(table, handle)?;
        Some(SharedFd::clone_from_slot(slot.standard_input))
    });
    let Some(optional_fd) = shared_fd_lookup else {
        return HR_ERR;
    };
    let Some(owned_fd) = optional_fd else {
        return HR_BROKEN;
    };
    let fd = owned_fd.raw();

    let deadline_nanoseconds = if timeout_milliseconds == 0 {
        None
    } else {
        deadline_ns(timeout_milliseconds)
    };

    loop {
        let bytes_written = unsafe { write(fd, source.as_ptr().cast::<c_void>(), source.len()) };
        if bytes_written >= 0 {
            return bytes_written as u64;
        }
        let error_number = last_errno();
        if error_number == EINTR {
            return HR_INTR;
        }
        if error_number == EPIPE {
            return HR_BROKEN;
        }
        if !is_eagain(error_number) {
            return HR_ERR;
        }
        if timeout_milliseconds == 0 {
            return HR_TIMEOUT;
        }
        let wait_milliseconds = match deadline_nanoseconds {
            None => u64::MAX,
            Some(deadline) => {
                let now = now_ns();
                if now >= deadline {
                    return HR_TIMEOUT;
                }
                (deadline - now).div_ceil(1_000_000)
            }
        };
        match wait_fd(fd, POLLOUT, wait_milliseconds) {
            WaitOutcome::Error => return HR_ERR,
            WaitOutcome::Timeout => return HR_TIMEOUT,
            WaitOutcome::Interrupted => return HR_INTR,
            WaitOutcome::Ready(ready_events)
                if (ready_events & (POLLERR | POLLHUP | POLLNVAL)) != 0 =>
            {
                return HR_BROKEN;
            }
            WaitOutcome::Ready(_) => {}
        }
    }
}

/// # Safety
/// `source_pointer` must be null or valid for reads of `source_length` bytes for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_host_stdout_write(
    source_pointer: *const u8,
    source_length: u64,
) -> u64 {
    unsafe { write_all_fd(1, source_pointer, source_length) }
}

/// # Safety
/// `source_pointer` must be null or valid for reads of `source_length` bytes for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_stderr_write(source_pointer: *const u8, source_length: u64) -> u64 {
    unsafe { write_all_fd(2, source_pointer, source_length) }
}

/// # Safety
/// `buffer_pointer` must be null or point to `buffer_length` initialized, writable bytes that nothing else accesses
/// for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_stdin_poll_read(
    buffer_pointer: *mut u8,
    buffer_length: u64,
    timeout_milliseconds: u64,
) -> u64 {
    let Some(buffer) = (unsafe { bytes_out(buffer_pointer, buffer_length) }) else {
        return HR_ERR;
    };
    if buffer.is_empty() {
        return HR_ERR;
    }
    match wait_fd(0, POLLIN, timeout_milliseconds) {
        WaitOutcome::Error => return HR_ERR,
        WaitOutcome::Timeout => return HR_TIMEOUT,
        WaitOutcome::Interrupted => return HR_INTR,
        WaitOutcome::Ready(ready_events) if (ready_events & POLLNVAL) != 0 => return HR_ERR,
        WaitOutcome::Ready(_) => {}
    }
    let bytes_read = unsafe { read(0, buffer.as_mut_ptr().cast::<c_void>(), buffer.len()) };
    if bytes_read >= 0 {
        return bytes_read as u64;
    }
    let error_number = last_errno();
    if error_number == EINTR {
        return HR_INTR;
    }
    if is_eagain(error_number) {
        return HR_TIMEOUT;
    }
    HR_ERR
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc::{hr_proc_free, hr_proc_spawn};
    use crate::sys::{HR_SPAWN_NEW_PGROUP, HR_SPAWN_PIPES};
    use core::ptr;
    use std::time::{Duration, Instant};

    #[test]
    fn pipe_read_waits_at_least_the_requested_timeout() {
        let command_arguments = b"/bin/sh\0-c\0sleep 2\0";
        let handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                command_arguments.as_ptr(),
                command_arguments.len() as u64,
                HR_SPAWN_PIPES | HR_SPAWN_NEW_PGROUP,
            )
        };
        assert_ne!(handle, 0);
        let mut buffer = [0u8; 8];
        let start_time = Instant::now();
        let read_result = unsafe {
            hr_pipe_read(
                handle,
                HR_PIPE_STDOUT,
                buffer.as_mut_ptr(),
                buffer.len() as u64,
                1,
            )
        };
        let waited = start_time.elapsed();
        hr_proc_free(handle);
        assert_eq!(read_result, HR_TIMEOUT);
        assert!(
            waited >= Duration::from_millis(1),
            "returned after {waited:?}"
        );
    }

    #[test]
    fn stderr_eof_prevents_poll_busy_wait() {
        let command_arguments = b"/bin/sh\0-c\0exec 2>&-; sleep 2\0";
        let handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                command_arguments.as_ptr(),
                command_arguments.len() as u64,
                HR_SPAWN_PIPES | HR_SPAWN_NEW_PGROUP,
            )
        };
        assert_ne!(handle, 0);

        let mut buffer = [0u8; 64];
        let bytes_read = unsafe {
            hr_pipe_read(
                handle,
                HR_PIPE_STDERR,
                buffer.as_mut_ptr(),
                buffer.len() as u64,
                2000,
            )
        };
        assert_eq!(bytes_read, 0, "expected EOF on closed stderr");

        let start_time = Instant::now();
        let mask = hr_pipe_poll_out_err(handle, 80);
        let elapsed = start_time.elapsed();
        assert_eq!(
            mask, 0,
            "poll should time out rather than returning POLLHUP on stderr"
        );
        assert!(
            elapsed >= Duration::from_millis(40),
            "poll returned too quickly ({elapsed:?}), indicating busy-wait"
        );

        assert_eq!(hr_proc_free(handle), 0);
    }

    #[test]
    fn pipe_read_write_huge_timeout_does_not_panic() {
        let command_arguments = b"/bin/sh\0-c\0read line; sleep 0.05; printf '%s' \"$line\"\0";
        let handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                command_arguments.as_ptr(),
                command_arguments.len() as u64,
                HR_SPAWN_PIPES | HR_SPAWN_NEW_PGROUP,
            )
        };
        assert_ne!(handle, 0);

        let huge_timeout = u64::MAX - 1;
        let payload = b"ok\n";
        let bytes_written =
            unsafe { hr_pipe_write(handle, payload.as_ptr(), payload.len() as u64, huge_timeout) };
        assert_eq!(bytes_written, payload.len() as u64);

        let mut buffer = [0u8; 16];
        let bytes_read = unsafe {
            hr_pipe_read(
                handle,
                HR_PIPE_STDOUT,
                buffer.as_mut_ptr(),
                buffer.len() as u64,
                huge_timeout,
            )
        };
        assert_eq!(bytes_read, 2);
        assert_eq!(&buffer[..2], b"ok");

        // Also exercise wait_fd directly with a huge timeout on an already-closed stdout fd (EOF ready).
        let standard_output_fd = with_procs(|table| {
            lookup_slot(table, handle)
                .and_then(|slot| SharedFd::clone_from_slot(slot.standard_output))
        });
        if let Some(owned_fd) = standard_output_fd {
            let outcome = wait_fd(owned_fd.raw(), POLLIN, huge_timeout);
            assert!(matches!(outcome, WaitOutcome::Ready(_)));
        }

        assert_eq!(hr_proc_free(handle), 0);
    }

    #[test]
    fn host_stdout_write_handles_empty_null_and_valid_slices() {
        assert_eq!(unsafe { hr_host_stdout_write(b"".as_ptr(), 0) }, 0);
        assert_eq!(unsafe { hr_host_stdout_write(ptr::null(), 4) }, HR_ERR);

        // Verify write_all_fd delivers exact bytes and reports HR_BROKEN on closed pipe reader.
        let pipe_descriptors = crate::os::make_pipe_cloexec().expect("pipe creation failed");
        let read_fd = pipe_descriptors[0];
        let write_fd = pipe_descriptors[1];
        let message = b"host-stdout-check\n";
        let bytes_written =
            unsafe { write_all_fd(write_fd, message.as_ptr(), message.len() as u64) };
        assert_eq!(bytes_written, message.len() as u64);

        let mut received = [0u8; 32];
        let bytes_read = unsafe {
            read(
                read_fd,
                received.as_mut_ptr().cast::<c_void>(),
                received.len(),
            )
        };
        assert_eq!(bytes_read, message.len() as isize);
        assert_eq!(&received[..message.len()], message);

        crate::os::close_if_valid(read_fd);
        let broken_result =
            unsafe { write_all_fd(write_fd, message.as_ptr(), message.len() as u64) };
        assert_eq!(broken_result, HR_BROKEN);
        crate::os::close_if_valid(write_fd);
    }

    #[test]
    fn poll_stdin_and_stderr_reports_timeout_stdin_stderr_both_and_errors() {
        let stdin_pipe = crate::os::make_pipe_cloexec().expect("stdin pipe creation failed");
        let stderr_pipe = crate::os::make_pipe_cloexec().expect("stderr pipe creation failed");
        let stdin_read = stdin_pipe[0];
        let stdin_write = stdin_pipe[1];
        let stderr_read = stderr_pipe[0];
        let stderr_write = stderr_pipe[1];

        // 1. Neither ready -> timeout (0)
        assert_eq!(poll_stdin_and_stderr_fds(stdin_read, stderr_read, 5), 0);

        // 2. Only stderr ready -> bit 1 (HR_POLL_STDERR)
        assert_eq!(unsafe { write_all_fd(stderr_write, b"e".as_ptr(), 1) }, 1);
        assert_eq!(
            poll_stdin_and_stderr_fds(stdin_read, stderr_read, 100),
            HR_POLL_STDERR
        );

        // 3. Both stdin and stderr ready -> HR_POLL_STDIN | HR_POLL_STDERR
        assert_eq!(unsafe { write_all_fd(stdin_write, b"i".as_ptr(), 1) }, 1);
        assert_eq!(
            poll_stdin_and_stderr_fds(stdin_read, stderr_read, 100),
            HR_POLL_STDIN | HR_POLL_STDERR
        );

        // 4. Drain stderr -> only stdin ready -> bit 0 (HR_POLL_STDIN)
        let mut drain_byte = [0u8; 1];
        assert_eq!(
            unsafe { read(stderr_read, drain_byte.as_mut_ptr().cast::<c_void>(), 1) },
            1
        );
        assert_eq!(
            poll_stdin_and_stderr_fds(stdin_read, stderr_read, 100),
            HR_POLL_STDIN
        );

        // 5. Closed stderr (-1) with readable stdin -> HR_POLL_STDIN; after draining stdin -> timeout (0)
        assert_eq!(
            poll_stdin_and_stderr_fds(stdin_read, -1, 100),
            HR_POLL_STDIN
        );
        assert_eq!(
            unsafe { read(stdin_read, drain_byte.as_mut_ptr().cast::<c_void>(), 1) },
            1
        );
        assert_eq!(poll_stdin_and_stderr_fds(stdin_read, -1, 5), 0);

        // 6. Guaranteed-invalid stdin fd -> HR_ERR (POLLNVAL) without reusing a closed fd number
        assert_eq!(poll_stdin_and_stderr_fds(c_int::MAX, -1, 10), HR_ERR);

        // 7. Public FFI entry: invalid non-zero handle returns HR_ERR
        assert_eq!(hr_poll_stdin_and_stderr(0xdead_beef, 10), HR_ERR);

        // 8. handle == 0 with injectable stdin fd polls stdin alone without depending on ambient fd 0
        assert_eq!(poll_stdin_and_handle_stderr(stdin_read, 0, 0), 0);
        assert_eq!(unsafe { write_all_fd(stdin_write, b"z".as_ptr(), 1) }, 1);
        assert_eq!(
            poll_stdin_and_handle_stderr(stdin_read, 0, 100),
            HR_POLL_STDIN
        );
        assert_eq!(
            unsafe { read(stdin_read, drain_byte.as_mut_ptr().cast::<c_void>(), 1) },
            1
        );

        crate::os::close_if_valid(stdin_read);
        crate::os::close_if_valid(stdin_write);
        crate::os::close_if_valid(stderr_read);
        crate::os::close_if_valid(stderr_write);

        // 9. Public FFI entry: live child emitting stderr sets bit 1 (2)
        let command_arguments = b"/bin/sh\0-c\0printf 'worker-err' >&2; sleep 2\0";
        let handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                command_arguments.as_ptr(),
                command_arguments.len() as u64,
                HR_SPAWN_PIPES | HR_SPAWN_NEW_PGROUP,
            )
        };
        assert_ne!(handle, 0);

        // Wait until child stderr becomes ready (independent of whether test runner stdin is readable)
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_stderr = false;
        while Instant::now() < deadline {
            let mask = hr_poll_stdin_and_stderr(handle, 50);
            assert_ne!(mask, HR_ERR);
            if (mask & HR_POLL_STDERR) != 0 {
                saw_stderr = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            saw_stderr,
            "hr_poll_stdin_and_stderr did not report worker stderr readiness"
        );

        let mut stderr_buffer = [0u8; 32];
        let bytes_read = unsafe {
            hr_pipe_read(
                handle,
                HR_PIPE_STDERR,
                stderr_buffer.as_mut_ptr(),
                stderr_buffer.len() as u64,
                1000,
            )
        };
        assert_eq!(bytes_read, 10);
        assert_eq!(&stderr_buffer[..10], b"worker-err");
        assert_eq!(hr_proc_free(handle), 0);
    }
}
