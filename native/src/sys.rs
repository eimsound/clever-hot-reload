//! Status/error sentinels, libc constants and layouts, and the raw POSIX bindings.

#[cfg(target_os = "linux")]
use core::ffi::c_ulong;
use core::ffi::{c_char, c_int, c_void};

// Status sentinels mirrored by `src/status/status.clvr` and bridge flags mirrored by
// `src/proc/proc.clvr`; `crate::parity` tests read those Clever sources and assert equality.
// `HR_ERR` / `HR_BROKEN` are defined in `stdio.rs` (because `hr_worker` compiles only that file)
// and re-exported here so `sys` exposes the complete sentinel set.
pub(crate) use crate::stdio::{HR_BROKEN, HR_ERR};
pub(crate) const HR_TIMEOUT: u64 = u64::MAX - 1;
pub(crate) const HR_TRUNC: u64 = u64::MAX - 3;
pub(crate) const HR_INTR: u64 = u64::MAX - 4;

pub(crate) const HR_SPAWN_INHERIT: u64 = 0;
pub(crate) const HR_SPAWN_PIPES: u64 = 1;
pub(crate) const HR_SPAWN_CAPTURE_OUT: u64 = 2;
pub(crate) const HR_SPAWN_NEW_PGROUP: u64 = 4;
/// Low bits of the `hr_proc_spawn` flags selecting the stdio mode (`HR_SPAWN_INHERIT` / `PIPES` / `CAPTURE_OUT`).
pub(crate) const HR_SPAWN_MODE_MASK: u64 = 3;

/// `which` selector of `hr_pipe_read` and readiness bits of `hr_pipe_poll_out_err`.
pub(crate) const HR_PIPE_STDOUT: u64 = 1;
pub(crate) const HR_PIPE_STDERR: u64 = 2;

/// Bitmask returned by `hr_poll_stdin_and_stderr`.
pub(crate) const HR_POLL_STDIN: u64 = 1;
pub(crate) const HR_POLL_STDERR: u64 = 2;

/// Return codes of `hr_fs_path_type` mirrored in `src/proc/proc.clvr`.
pub(crate) const HR_PATH_MISSING: u64 = 0;
pub(crate) const HR_PATH_FILE: u64 = 1;
pub(crate) const HR_PATH_DIR: u64 = 2;

/// First descriptor above `stdin` / `stdout` / `stderr`.
pub(crate) const FIRST_NON_STANDARD_FD: c_int = 3;

pub(crate) const F_DUPFD: c_int = 0;
#[cfg(target_os = "linux")]
pub(crate) const F_DUPFD_CLOEXEC: c_int = 1030;
#[cfg(target_os = "macos")]
pub(crate) const F_DUPFD_CLOEXEC: c_int = 67;
#[cfg(test)]
pub(crate) const F_GETFD: c_int = 1;
pub(crate) const F_SETFD: c_int = 2;
pub(crate) const F_GETFL: c_int = 3;
pub(crate) const F_SETFL: c_int = 4;
pub(crate) const FD_CLOEXEC: c_int = 1;

pub(crate) const O_RDONLY: c_int = 0;
#[cfg(target_os = "linux")]
pub(crate) const O_NONBLOCK: c_int = 0o4000;
#[cfg(target_os = "macos")]
pub(crate) const O_NONBLOCK: c_int = 0x0004;
#[cfg(target_os = "linux")]
pub(crate) const O_CLOEXEC: c_int = 0o2000000;
#[cfg(target_os = "macos")]
pub(crate) const O_CLOEXEC: c_int = 0x1000000;

pub(crate) const SIGKILL_OS: c_int = 9;
#[cfg(any(target_os = "linux", test))]
pub(crate) const SIGTERM_OS: c_int = 15;
/// `PR_SET_PDEATHSIG` argument: `prctl` is variadic and reads it as `unsigned long`.
#[cfg(target_os = "linux")]
pub(crate) const PARENT_DEATH_SIGNAL: c_ulong = SIGTERM_OS as c_ulong;
pub(crate) const SIG_DFL_VAL: usize = 0;

pub(crate) const ESRCH: c_int = 3;
pub(crate) const ENOMEM: c_int = 12;
pub(crate) const EEXIST: c_int = 17;
pub(crate) const EINVAL: c_int = 22;
pub(crate) const WNOHANG: c_int = 1;

#[cfg(target_os = "linux")]
pub(crate) type PthreadKey = u32;
#[cfg(target_os = "macos")]
pub(crate) type PthreadKey = usize;

#[cfg(target_os = "linux")]
pub(crate) const CLOCK_MONOTONIC: c_int = 1;
#[cfg(target_os = "macos")]
pub(crate) const CLOCK_MONOTONIC: c_int = 6;

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;

pub(crate) const PATH_MAX: usize = 4096;

#[cfg(target_os = "linux")]
pub(crate) const PR_SET_PDEATHSIG: c_int = 1;

#[repr(C)]
pub(crate) struct Timespec {
    pub(crate) tv_sec: i64,
    pub(crate) tv_nsec: i64,
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[repr(C)]
pub(crate) struct StatBuf {
    st_dev: u64,
    st_ino: u64,
    st_nlink: u64,
    st_mode: u32,
    st_uid: u32,
    st_gid: u32,
    _pad0: c_int,
    st_rdev: u64,
    st_size: i64,
    st_blksize: i64,
    st_blocks: i64,
    st_atime: i64,
    st_atime_nsec: i64,
    st_mtime: i64,
    st_mtime_nsec: i64,
    st_ctime: i64,
    st_ctime_nsec: i64,
    _unused: [i64; 3],
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[repr(C)]
pub(crate) struct StatBuf {
    st_dev: u64,
    st_ino: u64,
    st_mode: u32,
    st_nlink: u32,
    st_uid: u32,
    st_gid: u32,
    st_rdev: u64,
    _pad1: u64,
    st_size: i64,
    st_blksize: i32,
    _pad2: i32,
    st_blocks: i64,
    st_atime: i64,
    st_atime_nsec: i64,
    st_mtime: i64,
    st_mtime_nsec: i64,
    st_ctime: i64,
    st_ctime_nsec: i64,
    _unused: [u32; 2],
}

#[cfg(target_os = "macos")]
#[repr(C)]
pub(crate) struct StatBuf {
    st_dev: i32,
    st_mode: u16,
    st_nlink: u16,
    st_ino: u64,
    st_uid: u32,
    st_gid: u32,
    st_rdev: i32,
    st_atime: i64,
    st_atime_nsec: i64,
    st_mtime: i64,
    st_mtime_nsec: i64,
    st_ctime: i64,
    st_ctime_nsec: i64,
    st_birthtime: i64,
    st_birthtime_nsec: i64,
    st_size: i64,
    st_blocks: i64,
    st_blksize: i32,
    st_flags: u32,
    st_gen: u32,
    st_lspare: i32,
    st_qspare: [i64; 2],
}

impl StatBuf {
    pub(crate) fn zeroed() -> Self {
        unsafe { core::mem::zeroed() }
    }
    #[inline]
    #[allow(clippy::unnecessary_cast)] // `st_mode` is u16 on macOS, u32 on Linux.
    fn mode(&self) -> u32 {
        self.st_mode as u32
    }
    #[inline]
    pub(crate) fn is_reg(&self) -> bool {
        (self.mode() & S_IFMT) == S_IFREG
    }
    #[inline]
    pub(crate) fn is_dir(&self) -> bool {
        (self.mode() & S_IFMT) == S_IFDIR
    }
    #[inline]
    pub(crate) fn is_lnk(&self) -> bool {
        (self.mode() & S_IFMT) == S_IFLNK
    }
    #[inline]
    #[allow(clippy::unnecessary_cast)] // `st_dev` is i32 on macOS, u64 on Linux.
    pub(crate) fn dev(&self) -> u64 {
        self.st_dev as u64
    }
    #[inline]
    pub(crate) fn ino(&self) -> u64 {
        self.st_ino
    }
    #[inline]
    pub(crate) fn size(&self) -> u64 {
        if self.st_size > 0 {
            self.st_size as u64
        } else {
            0
        }
    }
    #[inline]
    pub(crate) fn mtime_ns(&self) -> u64 {
        let seconds = if self.st_mtime > 0 {
            self.st_mtime as u64
        } else {
            0
        };
        let nanoseconds = if self.st_mtime_nsec > 0 {
            self.st_mtime_nsec as u64
        } else {
            0
        };
        seconds
            .wrapping_mul(1_000_000_000)
            .wrapping_add(nanoseconds)
    }
}

#[cfg(target_os = "linux")]
#[repr(C)]
pub(crate) struct Dirent {
    d_ino: u64,
    d_off: i64,
    d_reclen: u16,
    d_type: u8,
    pub(crate) d_name: [u8; 256],
}

#[cfg(target_os = "macos")]
#[repr(C)]
pub(crate) struct Dirent {
    d_ino: u64,
    d_seekoff: u64,
    d_reclen: u16,
    d_namlen: u16,
    d_type: u8,
    pub(crate) d_name: [u8; 1024],
}

#[repr(C)]
pub(crate) struct Dir {
    _private: [u8; 0],
}

unsafe extern "C" {
    pub(crate) fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
    pub(crate) fn close(fd: c_int) -> c_int;
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn pipe(fds: *mut c_int) -> c_int;
    #[cfg(target_os = "linux")]
    pub(crate) fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    pub(crate) fn dup2(oldfd: c_int, newfd: c_int) -> c_int;
    pub(crate) fn fork() -> c_int;
    #[cfg(target_os = "linux")]
    pub(crate) fn getpid() -> c_int;
    #[cfg(target_os = "linux")]
    pub(crate) fn getppid() -> c_int;
    pub(crate) fn setpgid(pid: c_int, pgid: c_int) -> c_int;
    pub(crate) fn chdir(path: *const c_char) -> c_int;
    pub(crate) fn execvp(file: *const c_char, argv: *const *const c_char) -> c_int;
    pub(crate) fn _exit(status: c_int) -> !;
    pub(crate) fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    pub(crate) fn kill(pid: c_int, sig: c_int) -> c_int;
    pub(crate) fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    pub(crate) fn isatty(fd: c_int) -> c_int;
    pub(crate) fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
    pub(crate) fn sched_yield() -> c_int;
    pub(crate) fn pthread_key_create(
        key: *mut PthreadKey,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> c_int;
    pub(crate) fn pthread_setspecific(key: PthreadKey, value: *const c_void) -> c_int;
    pub(crate) fn pthread_getspecific(key: PthreadKey) -> *mut c_void;
    pub(crate) fn mkdir(path: *const c_char, mode: u32) -> c_int;
    pub(crate) fn realpath(path: *const c_char, resolved_path: *mut c_char) -> *mut c_char;
    #[cfg(target_os = "linux")]
    pub(crate) fn readlink(path: *const c_char, buf: *mut c_char, bufsiz: usize) -> isize;
    #[cfg(target_os = "macos")]
    pub(crate) fn _NSGetExecutablePath(buf: *mut c_char, bufsize: *mut u32) -> c_int;
    pub(crate) fn opendir(name: *const c_char) -> *mut Dir;
    pub(crate) fn closedir(dirp: *mut Dir) -> c_int;
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    pub(crate) fn readdir(dirp: *mut Dir) -> *mut Dirent;
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    #[link_name = "readdir$INODE64"]
    pub(crate) fn readdir(dirp: *mut Dir) -> *mut Dirent;
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    pub(crate) fn stat(path: *const c_char, buf: *mut StatBuf) -> c_int;
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    #[link_name = "stat$INODE64"]
    pub(crate) fn stat(path: *const c_char, buf: *mut StatBuf) -> c_int;
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    pub(crate) fn lstat(path: *const c_char, buf: *mut StatBuf) -> c_int;
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    #[link_name = "lstat$INODE64"]
    pub(crate) fn lstat(path: *const c_char, buf: *mut StatBuf) -> c_int;
    pub(crate) fn malloc(size: usize) -> *mut c_void;
    pub(crate) fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void;
    pub(crate) fn free(ptr: *mut c_void);
    pub(crate) fn strlen(s: *const c_char) -> usize;
    #[cfg(target_os = "linux")]
    pub(crate) fn prctl(option: c_int, ...) -> c_int;
    #[cfg(not(test))]
    pub(crate) fn abort() -> !;
}
