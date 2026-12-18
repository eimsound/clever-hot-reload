//! Process table with generational handles, and the `hr_proc_*` exports.

mod control;
mod spawn;

pub use control::{
    hr_proc_close_stdin, hr_proc_free, hr_proc_kill, hr_proc_pid, hr_proc_poll, hr_proc_status,
};
pub use spawn::{hr_proc_last_spawn_errno, hr_proc_spawn};

use core::cell::UnsafeCell;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::fd::{SharedFd, SharedFdInner};
use crate::stdio::{EINTR, last_errno};
use crate::sys::{WNOHANG, sched_yield, waitpid};

const MAX_PROCS: usize = 256;
static NEXT_GEN: AtomicU32 = AtomicU32::new(1);

pub(crate) struct ProcSlot {
    generation: u32, // 0 == empty slot (keeps PROCS 100% zero-initialized in .bss)
    pid: u32,
    has_process_group: bool,
    process_group_killed: bool,
    pub(crate) standard_input: *mut SharedFdInner,
    pub(crate) standard_output: *mut SharedFdInner,
    pub(crate) standard_error: *mut SharedFdInner,
    exited: bool,
    exit_code: u32,
    termination_signal: u32,
}

impl ProcSlot {
    const EMPTY: Self = Self {
        generation: 0,
        pid: 0,
        has_process_group: false,
        process_group_killed: false,
        standard_input: ptr::null_mut(),
        standard_output: ptr::null_mut(),
        standard_error: ptr::null_mut(),
        exited: false,
        exit_code: 0,
        termination_signal: 0,
    };

    #[inline]
    fn is_empty(&self) -> bool {
        self.generation == 0
    }

    pub(crate) fn take_stdin(&mut self) -> Option<SharedFd> {
        let slot_pointer = self.standard_input;
        self.standard_input = ptr::null_mut();
        SharedFd::from_raw_slot(slot_pointer)
    }

    pub(crate) fn take_stdout(&mut self) -> Option<SharedFd> {
        let slot_pointer = self.standard_output;
        self.standard_output = ptr::null_mut();
        SharedFd::from_raw_slot(slot_pointer)
    }

    pub(crate) fn take_stderr(&mut self) -> Option<SharedFd> {
        let slot_pointer = self.standard_error;
        self.standard_error = ptr::null_mut();
        SharedFd::from_raw_slot(slot_pointer)
    }

    fn record_wait_status(&mut self, status: c_int) {
        self.exited = true;
        let signal_number = status & 0x7f;
        if signal_number == 0 {
            self.exit_code = ((status >> 8) & 0xff) as u32;
            self.termination_signal = 0;
        } else if signal_number != 0x7f {
            // WIFSIGNALED: 0x7f in the low bits marks a stopped child, not a termination signal.
            self.exit_code = 0;
            self.termination_signal = signal_number as u32;
        } else {
            self.exit_code = 1;
            self.termination_signal = 0;
        }
    }

    fn poll_exit(&mut self) -> Result<bool, ()> {
        if self.exited {
            return Ok(true);
        }
        loop {
            let mut status: c_int = 0;
            let wait_result = unsafe { waitpid(self.pid as c_int, &mut status, WNOHANG) };
            if wait_result == 0 {
                return Ok(false);
            }
            if wait_result == self.pid as c_int {
                self.record_wait_status(status);
                return Ok(true);
            }
            if wait_result < 0 && last_errno() == EINTR {
                continue;
            }
            return Err(());
        }
    }

    fn wait_blocking(&mut self) {
        if self.exited {
            return;
        }
        loop {
            let mut status: c_int = 0;
            let wait_result = unsafe { waitpid(self.pid as c_int, &mut status, 0) };
            if wait_result == self.pid as c_int {
                self.record_wait_status(status);
                return;
            }
            if wait_result < 0 && last_errno() == EINTR {
                continue;
            }
            self.exited = true;
            return;
        }
    }
}

struct SpinMutex<T> {
    locked: AtomicBool,
    data: UnsafeCell<T>,
}

unsafe impl<T> Sync for SpinMutex<T> {}

impl<T> SpinMutex<T> {
    const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            data: UnsafeCell::new(value),
        }
    }

    fn with<F, R>(&self, callback: F) -> R
    where
        F: FnOnce(&mut T) -> R,
    {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            unsafe {
                let _ = sched_yield();
            }
        }
        let result = callback(unsafe { &mut *self.data.get() });
        self.locked.store(false, Ordering::Release);
        result
    }
}

static PROCS: SpinMutex<[ProcSlot; MAX_PROCS]> =
    SpinMutex::new([ProcSlot::EMPTY; MAX_PROCS]);

pub(crate) fn with_procs<F, R>(callback: F) -> R
where
    F: FnOnce(&mut [ProcSlot; MAX_PROCS]) -> R,
{
    PROCS.with(callback)
}

fn encode_handle(generation: u32, slot_index: usize) -> u64 {
    ((generation as u64) << 32) | ((slot_index + 1) as u64)
}

pub(crate) fn lookup_slot(table: &mut [ProcSlot], handle: u64) -> Option<&mut ProcSlot> {
    let one_based_index = (handle & 0xffff_ffff) as usize;
    let generation = (handle >> 32) as u32;
    if one_based_index == 0 || one_based_index > MAX_PROCS || generation == 0 {
        return None;
    }
    let slot = &mut table[one_based_index - 1];
    if slot.generation != generation {
        return None;
    }
    Some(slot)
}

fn take_slot(table: &mut [ProcSlot], handle: u64) -> Option<ProcSlot> {
    let one_based_index = (handle & 0xffff_ffff) as usize;
    let generation = (handle >> 32) as u32;
    if one_based_index == 0 || one_based_index > MAX_PROCS || generation == 0 {
        return None;
    }
    let slot = &mut table[one_based_index - 1];
    if slot.generation == generation {
        Some(core::mem::replace(slot, ProcSlot::EMPTY))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns `(exit_code, termination_signal)` recorded for a raw wait status.
    fn decode(status: c_int) -> (u32, u32) {
        let mut slot = ProcSlot::EMPTY;
        slot.record_wait_status(status);
        assert!(slot.exited);
        (slot.exit_code, slot.termination_signal)
    }

    #[test]
    fn wait_status_normal_exit_records_exit_code() {
        assert_eq!(decode(0), (0, 0));
        assert_eq!(decode(42 << 8), (42, 0));
        assert_eq!(decode(255 << 8), (255, 0));
    }

    #[test]
    fn wait_status_signal_death_records_signal() {
        assert_eq!(decode(9), (0, 9));
        assert_eq!(decode(15), (0, 15));
    }

    #[test]
    fn wait_status_core_dump_flag_is_stripped_from_signal() {
        assert_eq!(decode(0x80 | 11), (0, 11));
    }

    #[test]
    fn wait_status_stopped_is_not_signal_death() {
        // SIGSTOP (19) in the high byte, 0x7f marker in the low byte.
        assert_eq!(decode((19 << 8) | 0x7f), (1, 0));
    }
}
