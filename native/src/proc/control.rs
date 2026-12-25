//! Lifecycle control of spawned processes: pid, stdin close, poll, status, kill, free.

use core::ffi::c_int;

use super::{lookup_slot, take_slot, with_procs};
use crate::os::is_esrch;
use crate::stdio::{HR_ERR, last_errno};
use crate::sys::{SIGKILL_OS, kill};

#[unsafe(no_mangle)]
pub extern "C" fn hr_proc_pid(handle: u64) -> u64 {
    with_procs(|table| {
        lookup_slot(table, handle)
            .map(|slot| slot.pid as u64)
            .unwrap_or(0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hr_proc_close_stdin(handle: u64) -> u64 {
    let closed = with_procs(|table| {
        let Some(slot) = lookup_slot(table, handle) else {
            return Err(());
        };
        Ok(slot.take_stdin())
    });
    match closed {
        Ok(fd) => {
            drop(fd);
            0
        }
        Err(()) => HR_ERR,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn hr_proc_poll(handle: u64) -> u64 {
    with_procs(|table| {
        let Some(slot) = lookup_slot(table, handle) else {
            return HR_ERR;
        };
        match slot.poll_exit() {
            Ok(true) => 1,
            Ok(false) => 0,
            Err(()) => HR_ERR,
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hr_proc_status(handle: u64) -> u64 {
    with_procs(|table| {
        let Some(slot) = lookup_slot(table, handle) else {
            return HR_ERR;
        };
        if !slot.exited && !matches!(slot.poll_exit(), Ok(true)) {
            return HR_ERR;
        }
        if slot.termination_signal != 0 {
            (1u64 << 32) | (slot.termination_signal as u64)
        } else {
            slot.exit_code as u64
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hr_proc_kill(handle: u64, signal: u64) -> u64 {
    if signal == 0 || signal > 64 {
        return HR_ERR;
    }
    let operating_system_signal = signal as c_int;
    with_procs(|table| {
        let Some(slot) = lookup_slot(table, handle) else {
            return HR_ERR;
        };
        let pid = slot.pid as c_int;
        if slot.has_process_group {
            if slot.exited && slot.process_group_killed {
                return 0;
            }
            // Signal the entire process group even if the leader already exited, so grandchildren are cleaned up.
            let kill_result = unsafe { kill(-pid, operating_system_signal) };
            let no_such_process = kill_result != 0 && is_esrch(last_errno());
            if kill_result == 0 || no_such_process {
                if operating_system_signal == SIGKILL_OS || (slot.exited && no_such_process) {
                    slot.process_group_killed = true;
                }
                return 0;
            }
        }
        if slot.exited {
            return 0;
        }
        let kill_result = unsafe { kill(pid, operating_system_signal) };
        if kill_result == 0 || is_esrch(last_errno()) {
            0
        } else {
            HR_ERR
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hr_proc_free(handle: u64) -> u64 {
    let taken = with_procs(|table| take_slot(table, handle));
    let Some(mut slot) = taken else {
        return HR_ERR;
    };
    drop(slot.take_stdin());
    drop(slot.take_stdout());
    drop(slot.take_stderr());
    if slot.has_process_group && !slot.process_group_killed {
        let _ = unsafe { kill(-(slot.pid as c_int), SIGKILL_OS) };
        slot.process_group_killed = true;
    }
    if !slot.exited && !matches!(slot.poll_exit(), Ok(true)) {
        let _ = unsafe { kill(slot.pid as c_int, SIGKILL_OS) };
        slot.wait_blocking();
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipe::hr_pipe_read;
    use crate::proc::hr_proc_spawn;
    use crate::sys::{
        HR_INTR, HR_PIPE_STDOUT, HR_SPAWN_CAPTURE_OUT, HR_SPAWN_NEW_PGROUP, HR_TIMEOUT, SIGTERM_OS,
    };
    use core::ptr;
    use std::time::{Duration, Instant};

    #[test]
    fn handle_generation_prevents_aba_reuse() {
        let command_arguments = b"/bin/true\0";
        let first_handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                command_arguments.as_ptr(),
                command_arguments.len() as u64,
                0,
            )
        };
        assert_ne!(first_handle, 0);
        assert_eq!(hr_proc_free(first_handle), 0);

        let second_handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                command_arguments.as_ptr(),
                command_arguments.len() as u64,
                0,
            )
        };
        assert_ne!(second_handle, 0);
        assert_ne!(first_handle, second_handle);
        // Stale first_handle must be rejected even though second_handle occupies the same slot index
        assert_eq!(hr_proc_pid(first_handle), 0);
        assert_eq!(hr_proc_kill(first_handle, 15), HR_ERR);
        assert_eq!(hr_proc_free(second_handle), 0);
    }

    #[test]
    fn proc_free_after_poll_exit_returns_zero_cleanly() {
        let command_arguments = b"/bin/true\0";
        let handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                command_arguments.as_ptr(),
                command_arguments.len() as u64,
                HR_SPAWN_CAPTURE_OUT | HR_SPAWN_NEW_PGROUP,
            )
        };
        assert_ne!(handle, 0);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let poll_status = hr_proc_poll(handle);
            assert_ne!(poll_status, HR_ERR);
            if poll_status == 1 {
                break;
            }
            assert!(Instant::now() < deadline, "child did not exit in time");
            std::thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(hr_proc_kill(handle, SIGKILL_OS as u64), 0);
        assert_eq!(hr_proc_kill(handle, SIGKILL_OS as u64), 0);
        assert_eq!(hr_proc_free(handle), 0);
        assert_eq!(hr_proc_free(handle), HR_ERR);
    }

    #[test]
    fn proc_free_kills_surviving_grandchild_after_leader_exit() {
        struct KillOnDrop(c_int);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                if self.0 > 0 {
                    let _ = unsafe { kill(self.0, SIGKILL_OS) };
                }
            }
        }

        let command_arguments = b"/bin/sh\0-c\0sleep 30 </dev/null >/dev/null 2>&1 & echo $!\0";
        let handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                command_arguments.as_ptr(),
                command_arguments.len() as u64,
                HR_SPAWN_CAPTURE_OUT | HR_SPAWN_NEW_PGROUP,
            )
        };
        assert_ne!(handle, 0);

        let mut output = Vec::new();
        let mut buffer = [0u8; 64];
        loop {
            let bytes_read = unsafe {
                hr_pipe_read(
                    handle,
                    HR_PIPE_STDOUT,
                    buffer.as_mut_ptr(),
                    buffer.len() as u64,
                    2000,
                )
            };
            assert!(
                bytes_read != HR_ERR && bytes_read != HR_TIMEOUT && bytes_read != HR_INTR,
                "unexpected read status: {bytes_read}"
            );
            if bytes_read == 0 {
                break;
            }
            output.extend_from_slice(&buffer[..bytes_read as usize]);
        }
        let grandchild_pid: c_int = std::str::from_utf8(&output)
            .unwrap()
            .trim()
            .parse()
            .expect("expected grandchild pid on stdout");
        let _kill_guard = KillOnDrop(grandchild_pid);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let poll_status = hr_proc_poll(handle);
            assert_ne!(poll_status, HR_ERR);
            if poll_status == 1 {
                break;
            }
            assert!(Instant::now() < deadline, "leader did not exit in time");
            std::thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(
            unsafe { kill(grandchild_pid, 0) },
            0,
            "grandchild should still be alive after leader exited"
        );

        assert_eq!(hr_proc_free(handle), 0);

        let grandchild_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let probe_result = unsafe { kill(grandchild_pid, 0) };
            if probe_result != 0 && is_esrch(last_errno()) {
                break;
            }
            assert!(
                Instant::now() < grandchild_deadline,
                "grandchild {grandchild_pid} was not terminated by hr_proc_free"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn proc_kill_sigterm_esrch_on_exited_group_marks_pgroup_killed() {
        let command_arguments = b"/bin/true\0";
        let handle = unsafe {
            hr_proc_spawn(
                ptr::null(),
                0,
                command_arguments.as_ptr(),
                command_arguments.len() as u64,
                HR_SPAWN_CAPTURE_OUT | HR_SPAWN_NEW_PGROUP,
            )
        };
        assert_ne!(handle, 0);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let poll_status = hr_proc_poll(handle);
            assert_ne!(poll_status, HR_ERR);
            if poll_status == 1 {
                break;
            }
            assert!(Instant::now() < deadline, "child did not exit in time");
            std::thread::sleep(Duration::from_millis(5));
        }

        let killed_before =
            with_procs(|table| lookup_slot(table, handle).unwrap().process_group_killed);
        assert!(!killed_before, "process_group_killed should start false");

        assert_eq!(hr_proc_kill(handle, SIGTERM_OS as u64), 0);

        let killed_after =
            with_procs(|table| lookup_slot(table, handle).unwrap().process_group_killed);
        assert!(
            killed_after,
            "SIGTERM returning ESRCH on an exited group should mark process_group_killed"
        );

        assert_eq!(hr_proc_free(handle), 0);
    }
}
