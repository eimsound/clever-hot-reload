//! Minimal `#![no_std]` stdio bridge for Clever Workers (`hr_stdio_read`, `hr_stdio_write` only).
//!
//! Links only the 2 unbuffered POSIX stdio primitives (~3 KiB code, zero `std`, zero `libgcc_s.so.1`,
//! and zero host process/filesystem symbols).

#![cfg_attr(not(test), no_std)]

#[path = "../../src/stdio.rs"]
mod stdio;

pub use stdio::{hr_stdio_read, hr_stdio_write};

#[cfg(not(test))]
unsafe extern "C" {
    fn abort() -> !;
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}
