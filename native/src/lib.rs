//! Minimal `#![no_std]` POSIX OS primitive bridge for Clever `hot_reload`.
//!
//! Zero external crates and zero Rust `std` in release builds (`#![cfg_attr(not(test), no_std)]`) —
//! calls POSIX libc primitives directly, eliminating `libstd`, `gimli`/`addr2line`/`miniz_oxide`,
//! `libgcc_s.so.1`, and megabytes of `std` debuginfo from both the host CLI and every Worker binary.
//!
//! Only provides OS primitives absent from Clever's standard library:
//!   1. Subprocess spawn (inherit or piped stdio), non-blocking poll, kill, and handle cleanup.
//!   2. Binary pipe I/O (`poll` on stdout+stderr simultaneously, non-blocking read/write,
//!      distinct timeout/EOF/EPIPE/EINTR codes) + unbuffered stdio for Workers.
//!   3. Cross-directory filesystem metadata/read/scan emitting paths relative to each root
//!      (Clever's `Fs` sandboxes away `..`).
//!
//! Signals (`Net.trapSignals`/`Net.stopped`), sleeping (`Net.wait`), timed wait,
//! graceful `SIGTERM -> SIGKILL` stop, framing, debouncing, manifest parsing, and
//! hot-reload orchestration all live in Clever.

#![cfg_attr(not(test), no_std)]

mod buf;
mod fd;
mod fs;
mod os;
#[cfg(test)]
mod parity;
mod pipe;
mod proc;
mod stdio;
mod sys;

pub use fs::{
    hr_fs_mkdir_p, hr_fs_path_type, hr_fs_read_file, hr_fs_realpath, hr_fs_scan_tree,
    hr_fs_self_exe,
};
pub use pipe::{
    hr_host_stdout_write, hr_pipe_poll_out_err, hr_pipe_read, hr_pipe_write,
    hr_poll_stdin_and_stderr, hr_stderr_write, hr_stdin_poll_read,
};
pub use proc::{
    hr_proc_close_stdin, hr_proc_free, hr_proc_kill, hr_proc_last_spawn_errno, hr_proc_pid,
    hr_proc_poll, hr_proc_spawn, hr_proc_status,
};
pub use stdio::{hr_stdio_read, hr_stdio_write};

#[cfg(not(test))]
use sys::abort;

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}
