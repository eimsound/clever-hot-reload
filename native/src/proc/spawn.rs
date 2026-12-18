//! NUL-separated argv parsing and `hr_proc_spawn` (fork/exec with optional pipes).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use super::{NEXT_GEN, ProcSlot, encode_handle, with_procs};
use crate::buf::ByteBuf;
use crate::fd::SharedFd;
use crate::os::{bytes_in, close_if_valid, make_pipe_cloexec, set_nonblock};
use crate::stdio::{EAGAIN, EINTR, SIGPIPE_OS, ignore_sigpipe, last_errno, read, signal, write};
use crate::sys::{
    EINVAL, ENOMEM, HR_SPAWN_CAPTURE_OUT, HR_SPAWN_INHERIT, HR_SPAWN_NEW_PGROUP, HR_SPAWN_PIPES,
    O_CLOEXEC, O_RDONLY, PthreadKey, SIG_DFL_VAL, SIGKILL_OS, _exit, chdir, dup2, execvp, fork,
    free, isatty, kill, malloc, open, pthread_getspecific, pthread_key_create,
    pthread_setspecific, sched_yield, setpgid, waitpid,
};
#[cfg(target_os = "linux")]
use crate::sys::{PR_SET_PDEATHSIG, SIGTERM_OS, getpid, getppid, prctl};

const TLS_UNINIT: u8 = 0;
const TLS_INITING: u8 = 1;
const TLS_READY: u8 = 2;
const TLS_FAILED: u8 = 3;

static LAST_SPAWN_ERRNO_STATE: AtomicU8 = AtomicU8::new(TLS_UNINIT);
static LAST_SPAWN_ERRNO_KEY: AtomicUsize = AtomicUsize::new(0);

#[inline]
#[allow(clippy::unnecessary_cast)] // `PthreadKey` is u32 on Linux and usize on macOS.
fn spawn_errno_key() -> Option<PthreadKey> {
    match LAST_SPAWN_ERRNO_STATE.load(Ordering::Acquire) {
        TLS_READY => return Some(LAST_SPAWN_ERRNO_KEY.load(Ordering::Relaxed) as PthreadKey),
        TLS_FAILED => return None,
        _ => {}
    }
    if LAST_SPAWN_ERRNO_STATE
        .compare_exchange(
            TLS_UNINIT,
            TLS_INITING,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
    {
        let mut key: PthreadKey = 0;
        let create_result = unsafe { pthread_key_create(&mut key, None) };
        if create_result == 0 {
            LAST_SPAWN_ERRNO_KEY.store(key as usize, Ordering::Relaxed);
            LAST_SPAWN_ERRNO_STATE.store(TLS_READY, Ordering::Release);
            return Some(key);
        }
        LAST_SPAWN_ERRNO_STATE.store(TLS_FAILED, Ordering::Release);
        return None;
    }
    while LAST_SPAWN_ERRNO_STATE.load(Ordering::Acquire) == TLS_INITING {
        unsafe {
            let _ = sched_yield();
        }
    }
    if LAST_SPAWN_ERRNO_STATE.load(Ordering::Acquire) == TLS_READY {
        Some(LAST_SPAWN_ERRNO_KEY.load(Ordering::Relaxed) as PthreadKey)
    } else {
        None
    }
}

#[inline]
fn record_spawn_errno(error_number: c_int) {
    let stored_value = if error_number > 0 {
        error_number as usize
    } else {
        0
    };
    if let Some(key) = spawn_errno_key() {
        unsafe {
            let _ = pthread_setspecific(key, stored_value as *const c_void);
        }
    }
}

/// Return the POSIX `errno` recorded by the most recent `hr_proc_spawn` failure on the
/// calling thread (or `0` on success).
#[unsafe(no_mangle)]
pub extern "C" fn hr_proc_last_spawn_errno() -> u64 {
    let Some(key) = spawn_errno_key() else {
        return 0;
    };
    let stored_value = unsafe { pthread_getspecific(key) } as usize;
    stored_value as u64
}

/// Owned NUL-terminated argv array built in two minimal mallocs (data + pointer table).
struct CArgv {
    buffer: *mut u8,
    pointers: *mut *const c_char,
    #[cfg(test)]
    count: usize,
}

impl CArgv {
    /// Parse NUL-terminated argv bytes (`arg0\0arg1\0...`), preserving empty arguments (`""`).
    fn parse(raw: &[u8]) -> Option<Self> {
        if raw.is_empty() {
            return None;
        }
        let body = raw.strip_suffix(&[0]).unwrap_or(raw);
        if body.is_empty() || body[0] == 0 {
            return None;
        }
        let mut count = 1usize;
        for &byte in body {
            if byte == 0 {
                count += 1;
            }
        }
        let buffer_length = body.len().checked_add(1)?;
        let pointers_byte_length = count
            .checked_add(1)?
            .checked_mul(core::mem::size_of::<*const c_char>())?;
        let buffer = unsafe { malloc(buffer_length).cast::<u8>() };
        if buffer.is_null() {
            return None;
        }
        let pointers = unsafe { malloc(pointers_byte_length).cast::<*const c_char>() };
        if pointers.is_null() {
            unsafe { free(buffer.cast::<c_void>()) };
            return None;
        }
        unsafe {
            ptr::copy_nonoverlapping(body.as_ptr(), buffer, body.len());
            *buffer.add(body.len()) = 0;
            let mut pointer_index = 0usize;
            *pointers.add(pointer_index) = buffer.cast::<c_char>();
            pointer_index += 1;
            for i in 0..body.len() {
                if *buffer.add(i) == 0 {
                    *pointers.add(pointer_index) = buffer.add(i + 1).cast::<c_char>();
                    pointer_index += 1;
                }
            }
            *pointers.add(pointer_index) = ptr::null();
        }
        Some(Self {
            buffer,
            pointers,
            #[cfg(test)]
            count,
        })
    }

    #[inline]
    fn prog(&self) -> *const c_char {
        unsafe { *self.pointers }
    }

    #[inline]
    fn as_ptr(&self) -> *const *const c_char {
        self.pointers
    }
}

impl Drop for CArgv {
    fn drop(&mut self) {
        unsafe {
            if !self.pointers.is_null() {
                free(self.pointers.cast::<c_void>());
            }
            if !self.buffer.is_null() {
                free(self.buffer.cast::<c_void>());
            }
        }
    }
}

/// Store both ends as soon as the pipe exists, so a later setup failure can close them.
fn open_pipe(read_end: &mut c_int, write_end: &mut c_int) -> bool {
    let Some(pipe_descriptors) = make_pipe_cloexec() else {
        return false;
    };
    *read_end = pipe_descriptors[0];
    *write_end = pipe_descriptors[1];
    true
}

fn write_child_errno(fd: c_int, error_number: c_int) {
    let bytes = error_number.to_ne_bytes();
    unsafe {
        let _ = write(fd, bytes.as_ptr().cast::<c_void>(), bytes.len());
    }
}

/// # Safety
/// `working_directory_pointer` must be null or valid for reads of `working_directory_length` bytes,
/// and `arguments_pointer` null or valid for reads of `arguments_length` bytes, for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_proc_spawn(
    working_directory_pointer: *const u8,
    working_directory_length: u64,
    arguments_pointer: *const u8,
    arguments_length: u64,
    flags: u64,
) -> u64 {
    ignore_sigpipe();
    record_spawn_errno(0);
    let Some(working_directory_bytes) =
        (unsafe { bytes_in(working_directory_pointer, working_directory_length) })
    else {
        record_spawn_errno(EINVAL);
        return 0;
    };
    let Some(arguments_bytes) = (unsafe { bytes_in(arguments_pointer, arguments_length) }) else {
        record_spawn_errno(EINVAL);
        return 0;
    };
    let Some(parsed_arguments) = CArgv::parse(arguments_bytes) else {
        record_spawn_errno(EINVAL);
        return 0;
    };

    let mut working_directory_buffer: Option<ByteBuf> = None;
    let working_directory_c_string: *const c_char = if !working_directory_bytes.is_empty() {
        if working_directory_bytes.contains(&0) {
            record_spawn_errno(EINVAL);
            return 0;
        }
        let Some(mut directory_buffer) = ByteBuf::new(working_directory_bytes.len() + 1) else {
            record_spawn_errno(ENOMEM);
            return 0;
        };
        if !directory_buffer.push_bytes(working_directory_bytes) {
            record_spawn_errno(ENOMEM);
            return 0;
        }
        let Some(c_string_pointer) = directory_buffer.as_cstr() else {
            record_spawn_errno(ENOMEM);
            return 0;
        };
        working_directory_buffer = Some(directory_buffer);
        c_string_pointer
    } else {
        ptr::null()
    };

    let mode = flags & 3;
    // Never isolate an inherited-TTY child into a background process group (causes SIGTTIN stop).
    let standard_input_is_terminal = unsafe { isatty(0) != 0 };
    let create_process_group =
        (flags & HR_SPAWN_NEW_PGROUP) != 0 && !(mode == HR_SPAWN_INHERIT && standard_input_is_terminal);

    let Some(error_pipe) = make_pipe_cloexec() else {
        record_spawn_errno(last_errno());
        return 0;
    };

    let mut child_standard_input: c_int = -1;
    let mut parent_standard_input: c_int = -1;
    let mut child_standard_output: c_int = -1;
    let mut parent_standard_output: c_int = -1;
    let mut child_standard_error: c_int = -1;
    let mut parent_standard_error: c_int = -1;

    let setup_succeeded = if mode == HR_SPAWN_PIPES {
        open_pipe(&mut child_standard_input, &mut parent_standard_input)
            && open_pipe(&mut parent_standard_output, &mut child_standard_output)
            && open_pipe(&mut parent_standard_error, &mut child_standard_error)
    } else if mode == HR_SPAWN_CAPTURE_OUT {
        child_standard_input = unsafe { open(c"/dev/null".as_ptr(), O_RDONLY | O_CLOEXEC) };
        child_standard_input >= 0
            && open_pipe(&mut parent_standard_output, &mut child_standard_output)
            && open_pipe(&mut parent_standard_error, &mut child_standard_error)
    } else {
        true
    };

    if !setup_succeeded {
        record_spawn_errno(last_errno());
        close_if_valid(error_pipe[0]);
        close_if_valid(error_pipe[1]);
        close_if_valid(child_standard_input);
        close_if_valid(parent_standard_input);
        close_if_valid(child_standard_output);
        close_if_valid(parent_standard_output);
        close_if_valid(child_standard_error);
        close_if_valid(parent_standard_error);
        return 0;
    }

    #[cfg(target_os = "linux")]
    let parent_pid = unsafe { getpid() };

    let pid = unsafe { fork() };
    if pid < 0 {
        record_spawn_errno(last_errno());
        close_if_valid(error_pipe[0]);
        close_if_valid(error_pipe[1]);
        close_if_valid(child_standard_input);
        close_if_valid(parent_standard_input);
        close_if_valid(child_standard_output);
        close_if_valid(parent_standard_output);
        close_if_valid(child_standard_error);
        close_if_valid(parent_standard_error);
        return 0;
    }

    if pid == 0 {
        // ---- Child process: async-signal-safe calls only ----
        unsafe {
            let _ = signal(SIGPIPE_OS, SIG_DFL_VAL);
            if create_process_group {
                let _ = setpgid(0, 0);
            }
            #[cfg(target_os = "linux")]
            {
                let _ = prctl(PR_SET_PDEATHSIG, SIGTERM_OS);
                if getppid() != parent_pid {
                    _exit(127);
                }
            }
            if child_standard_input > 0 && dup2(child_standard_input, 0) < 0 {
                write_child_errno(error_pipe[1], last_errno());
                _exit(127);
            }
            if child_standard_output >= 0
                && child_standard_output != 1
                && dup2(child_standard_output, 1) < 0
            {
                write_child_errno(error_pipe[1], last_errno());
                _exit(127);
            }
            if child_standard_error >= 0
                && child_standard_error != 2
                && dup2(child_standard_error, 2) < 0
            {
                write_child_errno(error_pipe[1], last_errno());
                _exit(127);
            }
            if !working_directory_c_string.is_null() && chdir(working_directory_c_string) != 0 {
                write_child_errno(error_pipe[1], last_errno());
                _exit(127);
            }
            execvp(parsed_arguments.prog(), parsed_arguments.as_ptr());
            write_child_errno(error_pipe[1], last_errno());
            _exit(127);
        }
    }

    // ---- Parent process ----
    drop(working_directory_buffer);
    close_if_valid(error_pipe[1]);
    close_if_valid(child_standard_input);
    close_if_valid(child_standard_output);
    close_if_valid(child_standard_error);

    // Wait for execvp success (EOF via CLOEXEC) or failure (errno bytes written).
    let mut error_bytes = [0u8; 4];
    let mut error_bytes_read = 0usize;
    let mut read_io_error: c_int = 0;
    while error_bytes_read < error_bytes.len() {
        let bytes_read = unsafe {
            read(
                error_pipe[0],
                error_bytes.as_mut_ptr().add(error_bytes_read).cast::<c_void>(),
                error_bytes.len() - error_bytes_read,
            )
        };
        if bytes_read == 0 {
            break;
        }
        if bytes_read > 0 {
            error_bytes_read += bytes_read as usize;
            continue;
        }
        let error_number = last_errno();
        if error_number == EINTR {
            continue;
        }
        read_io_error = error_number;
        break;
    }
    close_if_valid(error_pipe[0]);

    let execution_failed = error_bytes_read > 0 || read_io_error != 0;
    if execution_failed {
        if error_bytes_read == error_bytes.len() {
            record_spawn_errno(c_int::from_ne_bytes(error_bytes));
        } else if read_io_error != 0 {
            record_spawn_errno(read_io_error);
        }
        let mut wait_status: c_int = 0;
        loop {
            let wait_result = unsafe { waitpid(pid, &mut wait_status, 0) };
            if wait_result >= 0 || last_errno() != EINTR {
                break;
            }
        }
        close_if_valid(parent_standard_input);
        close_if_valid(parent_standard_output);
        close_if_valid(parent_standard_error);
        return 0;
    }

    let standard_input = if parent_standard_input >= 0 {
        set_nonblock(parent_standard_input);
        SharedFd::new(parent_standard_input)
    } else {
        None
    };
    let standard_output = if parent_standard_output >= 0 {
        set_nonblock(parent_standard_output);
        SharedFd::new(parent_standard_output)
    } else {
        None
    };
    let standard_error = if parent_standard_error >= 0 {
        set_nonblock(parent_standard_error);
        SharedFd::new(parent_standard_error)
    } else {
        None
    };

    let mut generation = NEXT_GEN.fetch_add(1, Ordering::Relaxed);
    if generation == 0 {
        generation = NEXT_GEN.fetch_add(1, Ordering::Relaxed);
    }

    with_procs(|table| {
        for (slot_index, slot) in table.iter_mut().enumerate() {
            if slot.is_empty() {
                *slot = ProcSlot {
                    generation,
                    pid: pid as u32,
                    has_process_group: create_process_group,
                    process_group_killed: false,
                    standard_input: standard_input
                        .map(SharedFd::into_raw_slot)
                        .unwrap_or(ptr::null_mut()),
                    standard_output: standard_output
                        .map(SharedFd::into_raw_slot)
                        .unwrap_or(ptr::null_mut()),
                    standard_error: standard_error
                        .map(SharedFd::into_raw_slot)
                        .unwrap_or(ptr::null_mut()),
                    exited: false,
                    exit_code: 0,
                    termination_signal: 0,
                };
                return encode_handle(generation, slot_index);
            }
        }
        let _ = unsafe { kill(pid, SIGKILL_OS) };
        let mut wait_status: c_int = 0;
        let _ = unsafe { waitpid(pid, &mut wait_status, 0) };
        record_spawn_errno(EAGAIN);
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::strlen;
    use core::slice;

    #[test]
    fn parse_nul_argv_preserves_empty_args() {
        let raw = b"prog\0a\0\0b\0";
        let parsed_arguments = CArgv::parse(raw).unwrap();
        assert_eq!(parsed_arguments.count, 4);
        let strings: Vec<&str> = (0..parsed_arguments.count)
            .map(|i| unsafe {
                let argument_pointer = *parsed_arguments.pointers.add(i);
                let argument_length = strlen(argument_pointer);
                std::str::from_utf8(slice::from_raw_parts(
                    argument_pointer.cast::<u8>(),
                    argument_length,
                ))
                .unwrap()
            })
            .collect();
        assert_eq!(strings, vec!["prog", "a", "", "b"]);
    }

    /// Runs in a re-executed copy of this test binary: exhausting fds would break parallel tests.
    #[test]
    fn spawn_setup_failure_does_not_leak_fds() {
        const NAME: &str = "proc::spawn::tests::spawn_setup_failure_does_not_leak_fds";
        if std::env::var_os("HR_FD_LEAK_CHILD").is_none() {
            let command_output = std::process::Command::new("/bin/sh")
                .args(["-c", "ulimit -n 64 && exec \"$0\" --exact \"$1\" --nocapture"])
                .arg(std::env::current_exe().unwrap())
                .arg(NAME)
                .env("HR_FD_LEAK_CHILD", "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&command_output.stdout);
            assert!(
                command_output.status.success() && text.contains("1 passed"),
                "{text}\n{}",
                String::from_utf8_lossy(&command_output.stderr)
            );
            return;
        }
        let fill = || {
            let mut open_files = Vec::new();
            while let Ok(file) = std::fs::File::open("/dev/null") {
                open_files.push(file);
            }
            open_files
        };
        let command_arguments = b"/bin/true\0";
        let mut held = fill();
        // PIPES needs 8 fds (errno pipe + 3 pipes); CAPTURE_OUT needs 7 (errno pipe + null + 2 pipes).
        for (mode, needed) in [(HR_SPAWN_PIPES, 8), (HR_SPAWN_CAPTURE_OUT, 7)] {
            for free_count in 0..needed {
                held.truncate(held.len() - free_count);
                let handle = unsafe {
                    hr_proc_spawn(
                        ptr::null(),
                        0,
                        command_arguments.as_ptr(),
                        command_arguments.len() as u64,
                        mode,
                    )
                };
                assert_eq!(handle, 0, "mode {mode} with {free_count} free fds");
                let refill = fill();
                assert_eq!(refill.len(), free_count, "mode {mode} leaked fds");
                held.extend(refill);
            }
        }
    }

    #[test]
    fn parse_nul_argv_rejects_empty_prog() {
        assert!(CArgv::parse(b"").is_none());
        assert!(CArgv::parse(b"\0arg\0").is_none());
    }

    #[test]
    fn spawn_preserves_child_errno_and_resets_on_success() {
        use crate::proc::hr_proc_free;
        const ENOENT: u64 = 2;

        let missing_binary = b"/nonexistent_hr_binary_xyz_12345\0";
        let first_handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                missing_binary.as_ptr(),
                missing_binary.len() as u64,
                HR_SPAWN_CAPTURE_OUT,
            )
        };
        assert_eq!(first_handle, 0);
        assert_eq!(hr_proc_last_spawn_errno(), ENOENT);

        let missing_working_directory = b"/nonexistent_hr_dir_xyz_12345";
        let valid_binary = b"/bin/true\0";
        let second_handle = unsafe {
            hr_proc_spawn(
                missing_working_directory.as_ptr(),
                missing_working_directory.len() as u64,
                valid_binary.as_ptr(),
                valid_binary.len() as u64,
                HR_SPAWN_CAPTURE_OUT,
            )
        };
        assert_eq!(second_handle, 0);
        assert_eq!(hr_proc_last_spawn_errno(), ENOENT);

        let third_handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                valid_binary.as_ptr(),
                valid_binary.len() as u64,
                HR_SPAWN_CAPTURE_OUT,
            )
        };
        assert_ne!(third_handle, 0);
        assert_eq!(hr_proc_last_spawn_errno(), 0);
        assert_eq!(hr_proc_free(third_handle), 0);
    }

    #[test]
    fn spawn_errno_is_thread_local_under_concurrent_spawns() {
        use crate::proc::hr_proc_free;
        use std::sync::{Arc, Barrier};
        use std::thread;

        const ENOENT: u64 = 2;
        const ITERATIONS: usize = 20;

        let first_barrier = Arc::new(Barrier::new(3));
        let second_barrier = Arc::new(Barrier::new(3));

        let first_barrier_invalid_argument = Arc::clone(&first_barrier);
        let second_barrier_invalid_argument = Arc::clone(&second_barrier);
        let invalid_argument_thread = thread::spawn(move || {
            for _ in 0..ITERATIONS {
                let handle =
                    unsafe { hr_proc_spawn(ptr::null(), 0, ptr::null(), 0, HR_SPAWN_CAPTURE_OUT) };
                assert_eq!(handle, 0);
                // Wait until sibling threads have overwritten their own TLS errno slots.
                first_barrier_invalid_argument.wait();
                assert_eq!(hr_proc_last_spawn_errno(), EINVAL as u64);
                second_barrier_invalid_argument.wait();
            }
        });

        let first_barrier_missing_binary = Arc::clone(&first_barrier);
        let second_barrier_missing_binary = Arc::clone(&second_barrier);
        let missing_binary_thread = thread::spawn(move || {
            let missing_binary = b"/nonexistent_hr_tls_binary_xyz_98765\0";
            for _ in 0..ITERATIONS {
                let handle = unsafe {
                    hr_proc_spawn(
                        ptr::null(),
                        0,
                        missing_binary.as_ptr(),
                        missing_binary.len() as u64,
                        HR_SPAWN_CAPTURE_OUT,
                    )
                };
                assert_eq!(handle, 0);
                first_barrier_missing_binary.wait();
                assert_eq!(hr_proc_last_spawn_errno(), ENOENT);
                second_barrier_missing_binary.wait();
            }
        });

        let first_barrier_valid = Arc::clone(&first_barrier);
        let second_barrier_valid = Arc::clone(&second_barrier);
        let valid_binary_thread = thread::spawn(move || {
            let valid_binary = b"/bin/true\0";
            for _ in 0..ITERATIONS {
                let handle = unsafe {
                    hr_proc_spawn(
                        ptr::null(),
                        0,
                        valid_binary.as_ptr(),
                        valid_binary.len() as u64,
                        HR_SPAWN_CAPTURE_OUT,
                    )
                };
                assert_ne!(handle, 0);
                first_barrier_valid.wait();
                assert_eq!(hr_proc_last_spawn_errno(), 0);
                assert_eq!(hr_proc_free(handle), 0);
                second_barrier_valid.wait();
            }
        });

        invalid_argument_thread.join().unwrap();
        missing_binary_thread.join().unwrap();
        valid_binary_thread.join().unwrap();
    }
}
