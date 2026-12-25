//! Cross-directory filesystem primitives and tree scan (Clever `Fs` sandboxes away `..`).

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use crate::buf::{ByteBuf, DevInoSet, InsertOutcome};
use crate::os::{bytes_in, bytes_out, close_if_valid, with_cstr};
use crate::stdio::{EINTR, last_errno, read};
#[cfg(target_os = "macos")]
use crate::sys::_NSGetExecutablePath;
#[cfg(target_os = "linux")]
use crate::sys::readlink;
use crate::sys::{
    EEXIST, HR_ERR, HR_PATH_DIR, HR_PATH_FILE, HR_PATH_MISSING, HR_TRUNC, O_CLOEXEC, O_RDONLY,
    PATH_MAX, StatBuf, closedir, free, lstat, mkdir, open, opendir, readdir, realpath, stat,
    strlen,
};

/// # Safety
/// `path_pointer` must be null or valid for reads of `path_length` bytes for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_fs_path_type(path_pointer: *const u8, path_length: u64) -> u64 {
    let Some(path_bytes) = (unsafe { bytes_in(path_pointer, path_length) }) else {
        return HR_PATH_MISSING;
    };
    if path_bytes.is_empty() {
        return HR_PATH_MISSING;
    }
    with_cstr(path_bytes, |c_path| {
        let mut file_metadata = StatBuf::zeroed();
        if unsafe { stat(c_path, &mut file_metadata) } != 0 {
            return HR_PATH_MISSING;
        }
        if file_metadata.is_reg() {
            HR_PATH_FILE
        } else if file_metadata.is_dir() {
            HR_PATH_DIR
        } else {
            3
        }
    })
    .unwrap_or(HR_PATH_MISSING)
}

/// # Safety
/// `path_pointer` must be null or valid for reads of `path_length` bytes for the duration of the call.
/// `output_pointer` must be null or point to `output_length` initialized, writable bytes that nothing else accesses
/// for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_fs_read_file(
    path_pointer: *const u8,
    path_length: u64,
    output_pointer: *mut u8,
    output_length: u64,
) -> u64 {
    let Some(path_bytes) = (unsafe { bytes_in(path_pointer, path_length) }) else {
        return HR_ERR;
    };
    let Some(output) = (unsafe { bytes_out(output_pointer, output_length) }) else {
        return HR_ERR;
    };
    if path_bytes.is_empty() {
        return HR_ERR;
    }
    let Some(fd) = with_cstr(path_bytes, |c_path| unsafe {
        open(c_path, O_RDONLY | O_CLOEXEC)
    }) else {
        return HR_ERR;
    };
    if fd < 0 {
        return HR_ERR;
    }

    let mut total_read = 0usize;
    while total_read < output.len() {
        let bytes_read = unsafe {
            read(
                fd,
                output.as_mut_ptr().add(total_read).cast::<c_void>(),
                output.len() - total_read,
            )
        };
        if bytes_read == 0 {
            break;
        }
        if bytes_read > 0 {
            total_read += bytes_read as usize;
            continue;
        }
        if last_errno() == EINTR {
            continue;
        }
        close_if_valid(fd);
        return HR_ERR;
    }
    let mut probe_byte = [0u8; 1];
    let is_truncated = loop {
        let bytes_read = unsafe { read(fd, probe_byte.as_mut_ptr().cast::<c_void>(), 1) };
        if bytes_read > 0 {
            break true;
        }
        if bytes_read == 0 {
            break false;
        }
        if last_errno() == EINTR {
            continue;
        }
        break false;
    };
    close_if_valid(fd);
    if is_truncated {
        HR_TRUNC
    } else {
        total_read as u64
    }
}

/// # Safety
/// `c_path` must be a valid, non-null pointer to a NUL-terminated C string for the duration of the call.
unsafe fn copy_realpath(c_path: *const c_char, output: &mut [u8]) -> u64 {
    let resolved_pointer = unsafe { realpath(c_path, ptr::null_mut()) };
    if resolved_pointer.is_null() {
        return HR_ERR;
    }
    let resolved_length = unsafe { strlen(resolved_pointer) };
    let result = if resolved_length == 0 {
        HR_ERR
    } else if resolved_length > output.len() {
        HR_TRUNC
    } else {
        unsafe {
            ptr::copy_nonoverlapping(
                resolved_pointer.cast::<u8>(),
                output.as_mut_ptr(),
                resolved_length,
            );
        }
        resolved_length as u64
    };
    unsafe { free(resolved_pointer.cast::<c_void>()) };
    result
}

/// # Safety
/// `path_pointer` must be null or valid for reads of `path_length` bytes for the duration of the call.
/// `output_pointer` must be null or point to `output_length` initialized, writable bytes that nothing else accesses
/// for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_fs_realpath(
    path_pointer: *const u8,
    path_length: u64,
    output_pointer: *mut u8,
    output_length: u64,
) -> u64 {
    let Some(path_bytes) = (unsafe { bytes_in(path_pointer, path_length) }) else {
        return HR_ERR;
    };
    let Some(output) = (unsafe { bytes_out(output_pointer, output_length) }) else {
        return HR_ERR;
    };
    if path_bytes.is_empty() {
        return HR_ERR;
    }
    with_cstr(path_bytes, |c_path| unsafe {
        copy_realpath(c_path, output)
    })
    .unwrap_or(HR_ERR)
}

/// Resolve the canonical path of the currently executing binary into `output_pointer[..output_length]`.
/// Uses `readlink("/proc/self/exe")` on Linux and `_NSGetExecutablePath` canonicalized via
/// `realpath` on macOS so both platforms return a canonical executable path.
///
/// Platform note: on Linux, if the executing binary has been unlinked or replaced on disk,
/// the kernel appends a `" (deleted)"` suffix to `/proc/self/exe`; callers resolving sibling
/// files should treat that suffix as an unlinked/replaced binary path.
///
/// Returns byte count written on success, `HR_TRUNC` if the output buffer is too small,
/// or `HR_ERR` on error.
///
/// # Safety
/// `output_pointer` must be null or point to `output_length` initialized, writable bytes that nothing else accesses
/// for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_fs_self_exe(output_pointer: *mut u8, output_length: u64) -> u64 {
    let Some(output) = (unsafe { bytes_out(output_pointer, output_length) }) else {
        return HR_ERR;
    };

    #[cfg(target_os = "linux")]
    {
        let mut stack_buffer = [0u8; PATH_MAX + 1];
        let bytes_read = unsafe {
            readlink(
                c"/proc/self/exe".as_ptr(),
                stack_buffer.as_mut_ptr().cast::<c_char>(),
                stack_buffer.len(),
            )
        };
        if bytes_read <= 0 {
            return HR_ERR;
        }
        let path_length = bytes_read as usize;
        if path_length > PATH_MAX || path_length > output.len() {
            return HR_TRUNC;
        }
        output[..path_length].copy_from_slice(&stack_buffer[..path_length]);
        path_length as u64
    }

    #[cfg(target_os = "macos")]
    {
        let mut stack_buffer = [0u8; PATH_MAX];
        let mut buffer_size = stack_buffer.len() as u32;
        let status = unsafe {
            _NSGetExecutablePath(stack_buffer.as_mut_ptr().cast::<c_char>(), &mut buffer_size)
        };
        if status == 0 {
            let raw_c_path = stack_buffer.as_ptr().cast::<c_char>();
            if unsafe { strlen(raw_c_path) } == 0 {
                return HR_ERR;
            }
            return unsafe { copy_realpath(raw_c_path, output) };
        }
        if buffer_size == 0 {
            return HR_ERR;
        }
        let Some(heap_buffer) = ByteBuf::new(buffer_size as usize) else {
            return HR_ERR;
        };
        let mut retry_size = buffer_size;
        if unsafe { _NSGetExecutablePath(heap_buffer.pointer.cast::<c_char>(), &mut retry_size) }
            != 0
        {
            return HR_ERR;
        }
        let raw_c_path = heap_buffer.pointer.cast::<c_char>();
        if unsafe { strlen(raw_c_path) } == 0 {
            return HR_ERR;
        }
        unsafe { copy_realpath(raw_c_path, output) }
    }
}

fn is_existing_dir(c_path: *const c_char) -> bool {
    let mut file_metadata = StatBuf::zeroed();
    unsafe { stat(c_path, &mut file_metadata) == 0 && file_metadata.is_dir() }
}

/// # Safety
/// `path_pointer` must be null or valid for reads of `path_length` bytes for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_fs_mkdir_p(path_pointer: *const u8, path_length: u64) -> u64 {
    let Some(path_bytes) = (unsafe { bytes_in(path_pointer, path_length) }) else {
        return HR_ERR;
    };
    if path_bytes.is_empty() || path_bytes.contains(&0) {
        return HR_ERR;
    }
    let Some(mut path_buffer) = ByteBuf::new(path_bytes.len() + 1) else {
        return HR_ERR;
    };
    if !path_buffer.push_bytes(path_bytes) {
        return HR_ERR;
    }
    let Some(_) = path_buffer.as_cstr() else {
        return HR_ERR;
    };

    // Fast path: already exists as directory
    if is_existing_dir(path_buffer.pointer.cast::<c_char>()) {
        return 0;
    }

    let total_length = path_bytes.len();
    let mut i = 0usize;
    while i < total_length {
        // Skip leading or repeated slashes
        while i < total_length && path_bytes[i] == b'/' {
            i += 1;
        }
        if i >= total_length {
            break;
        }
        while i < total_length && path_bytes[i] != b'/' {
            i += 1;
        }
        unsafe {
            let saved_byte = *path_buffer.pointer.add(i);
            *path_buffer.pointer.add(i) = 0;
            let mkdir_result = mkdir(path_buffer.pointer.cast::<c_char>(), 0o777);
            if mkdir_result != 0 {
                let error_number = last_errno();
                if error_number != EEXIST || !is_existing_dir(path_buffer.pointer.cast::<c_char>())
                {
                    *path_buffer.pointer.add(i) = saved_byte;
                    return HR_ERR;
                }
            }
            *path_buffer.pointer.add(i) = saved_byte;
        }
    }
    0
}

/// Validate a NUL-separated filter list: tokens may not contain path separators (`/`).
fn validate_nul_list(list: &[u8]) -> bool {
    !list.contains(&b'/')
}

/// Check whether `needle` matches any non-empty NUL-separated token in `nul_list`.
#[inline]
fn nul_list_contains(nul_list: &[u8], needle: &[u8]) -> bool {
    if nul_list.is_empty() || needle.is_empty() {
        return false;
    }
    let mut start = 0usize;
    let list_length = nul_list.len();
    while start < list_length {
        let mut end = start;
        while end < list_length && nul_list[end] != 0 {
            end += 1;
        }
        if end > start && &nul_list[start..end] == needle {
            return true;
        }
        start = end + 1;
    }
    false
}

/// Return true if a NUL-separated list contains at least one non-empty entry.
#[inline]
fn nul_list_has_entries(nul_list: &[u8]) -> bool {
    nul_list.iter().any(|&byte| byte != 0)
}

#[derive(Clone, Copy)]
struct ScanRules<'a> {
    ignored_directories: &'a [u8],
    watched_extensions: &'a [u8],
    watched_names: &'a [u8],
    filter_files: bool,
}

impl<'a> ScanRules<'a> {
    fn from_slices(
        ignored_directories: &'a [u8],
        watched_extensions: &'a [u8],
        watched_names: &'a [u8],
    ) -> Option<Self> {
        if !validate_nul_list(ignored_directories)
            || !validate_nul_list(watched_extensions)
            || !validate_nul_list(watched_names)
        {
            return None;
        }
        let filter_files =
            nul_list_has_entries(watched_extensions) || nul_list_has_entries(watched_names);
        Some(Self {
            ignored_directories,
            watched_extensions,
            watched_names,
            filter_files,
        })
    }

    #[inline]
    fn should_prune_subdir(&self, name: &[u8]) -> bool {
        name.first() == Some(&b'.') || nul_list_contains(self.ignored_directories, name)
    }

    /// Filter watched source filenames using Clever-supplied extension and exact-name rules.
    /// If both `watched_extensions` and `watched_names` are empty, falls back to matching all non-hidden,
    /// non-backup regular files so the caller can apply filtering in Clever.
    #[inline]
    fn should_watch_filename(&self, name: &[u8]) -> bool {
        if name.is_empty() || name[0] == b'.' || name[name.len() - 1] == b'~' {
            return false;
        }
        if !self.filter_files {
            return true;
        }
        if nul_list_contains(self.watched_names, name) {
            return true;
        }
        let mut dot_position = None;
        let mut i = name.len();
        while i > 0 {
            i -= 1;
            if name[i] == b'.' {
                dot_position = Some(i);
                break;
            }
        }
        match dot_position {
            Some(position) if position > 0 => {
                let extension = &name[position + 1..];
                nul_list_contains(self.watched_extensions, extension)
            }
            _ => false,
        }
    }
}

struct ScanCtx<'a> {
    output: &'a mut [u8],
    position: usize,
    truncated: bool,
    failed: bool,
    visited: DevInoSet,
    rules: ScanRules<'a>,
}

impl<'a> ScanCtx<'a> {
    fn new(output: &'a mut [u8], rules: ScanRules<'a>) -> Self {
        Self {
            output,
            position: 0,
            truncated: false,
            failed: false,
            visited: DevInoSet::new(),
            rules,
        }
    }

    fn emit_rel_entry(&mut self, relative_path: &[u8], file_metadata: &StatBuf) {
        if self.truncated || self.failed {
            return;
        }
        if relative_path.len() > u32::MAX as usize {
            return;
        }
        let record_length = 20usize.saturating_add(relative_path.len());
        if record_length > self.output.len().saturating_sub(self.position) {
            self.truncated = true;
            return;
        }
        let destination = &mut self.output[self.position..self.position + record_length];
        destination[0..8].copy_from_slice(&file_metadata.mtime_ns().to_le_bytes());
        destination[8..16].copy_from_slice(&file_metadata.size().to_le_bytes());
        destination[16..20].copy_from_slice(&(relative_path.len() as u32).to_le_bytes());
        destination[20..].copy_from_slice(relative_path);
        self.position += record_length;
    }
}

fn walk_rel(
    context: &mut ScanCtx<'_>,
    path_buffer: &mut ByteBuf,
    relative_offset: usize,
    depth: usize,
) {
    if context.truncated || context.failed || depth > 64 {
        return;
    }
    let Some(directory_c_string) = path_buffer.as_cstr() else {
        context.failed = true;
        return;
    };
    let directory_handle = unsafe { opendir(directory_c_string) };
    if directory_handle.is_null() {
        return;
    }

    let base_length = path_buffer.length;
    let needs_slash = base_length > 0 && path_buffer.as_slice()[base_length - 1] != b'/';

    loop {
        if context.truncated || context.failed {
            break;
        }
        let entry = unsafe { readdir(directory_handle) };
        if entry.is_null() {
            break;
        }
        let name_pointer = unsafe { (*entry).d_name.as_ptr().cast::<c_char>() };
        let name_length = unsafe { strlen(name_pointer) };
        let name = unsafe { slice::from_raw_parts(name_pointer.cast::<u8>(), name_length) };
        if name == b"." || name == b".." {
            continue;
        }

        path_buffer.truncate(base_length);
        if needs_slash && !path_buffer.push(b'/') {
            context.failed = true;
            break;
        }
        if !path_buffer.push_bytes(name) {
            context.failed = true;
            break;
        }
        let Some(full_c_string) = path_buffer.as_cstr() else {
            context.failed = true;
            break;
        };

        let mut file_metadata = StatBuf::zeroed();
        if unsafe { lstat(full_c_string, &mut file_metadata) } != 0 {
            continue;
        }
        if file_metadata.is_lnk() && unsafe { stat(full_c_string, &mut file_metadata) } != 0 {
            continue;
        }

        if file_metadata.is_dir() {
            // Only prune subdirectories BELOW root (never root's own ancestors!).
            if !context.rules.should_prune_subdir(name) {
                match context
                    .visited
                    .insert(file_metadata.dev(), file_metadata.ino())
                {
                    InsertOutcome::Inserted => {
                        walk_rel(context, path_buffer, relative_offset, depth + 1);
                    }
                    InsertOutcome::AlreadyPresent => {}
                    InsertOutcome::OutOfMemory => {
                        context.failed = true;
                        break;
                    }
                }
            }
        } else if file_metadata.is_reg() && context.rules.should_watch_filename(name) {
            let full_path = path_buffer.as_slice();
            if relative_offset <= full_path.len() {
                let relative_path = &full_path[relative_offset..];
                let relative_path = relative_path.strip_prefix(b"/").unwrap_or(relative_path);
                context.emit_rel_entry(relative_path, &file_metadata);
            }
        }
    }

    path_buffer.truncate(base_length);
    unsafe {
        let _ = closedir(directory_handle);
    }
}

/// Recursively scan `root` into packed binary records with **relative paths**:
///   `[mtime_ns: u64 LE][size: u64 LE][rel_path_len: u32 LE][rel_path_bytes]`
/// When `root` itself is a single regular file, emits one record with `rel_path_len == 0`.
///
/// Filter lists (`ignored_directories`, `watched_extensions`, `watched_names`) are NUL-separated byte slices
/// supplied by the Clever watcher (Single Source of Truth). If both `watched_extensions` and
/// `watched_names` are empty, all non-hidden, non-backup regular files are emitted.
///
/// # Safety
/// `root_pointer`, `ignored_directories_pointer`, `watched_extensions_pointer`, and `watched_names_pointer` must be null or valid
/// for reads of their respective byte lengths for the duration of the call.
/// `output_pointer` must be null or point to `output_length` initialized, writable bytes that nothing else accesses
/// for the duration of the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hr_fs_scan_tree(
    root_pointer: *const u8,
    root_length: u64,
    ignored_directories_pointer: *const u8,
    ignored_directories_length: u64,
    watched_extensions_pointer: *const u8,
    watched_extensions_length: u64,
    watched_names_pointer: *const u8,
    watched_names_length: u64,
    output_pointer: *mut u8,
    output_length: u64,
) -> u64 {
    let Some(root_bytes) = (unsafe { bytes_in(root_pointer, root_length) }) else {
        return HR_ERR;
    };
    let Some(ignored_directories) =
        (unsafe { bytes_in(ignored_directories_pointer, ignored_directories_length) })
    else {
        return HR_ERR;
    };
    let Some(watched_extensions) =
        (unsafe { bytes_in(watched_extensions_pointer, watched_extensions_length) })
    else {
        return HR_ERR;
    };
    let Some(watched_names) = (unsafe { bytes_in(watched_names_pointer, watched_names_length) })
    else {
        return HR_ERR;
    };
    let Some(output) = (unsafe { bytes_out(output_pointer, output_length) }) else {
        return HR_ERR;
    };
    if root_bytes.is_empty() || root_bytes.contains(&0) {
        return HR_ERR;
    }
    let Some(rules) =
        ScanRules::from_slices(ignored_directories, watched_extensions, watched_names)
    else {
        return HR_ERR;
    };

    let mut file_metadata = StatBuf::zeroed();
    let Some(metadata_succeeded) = with_cstr(root_bytes, |c_root| unsafe {
        stat(c_root, &mut file_metadata) == 0
    }) else {
        return HR_ERR;
    };
    if !metadata_succeeded {
        return HR_ERR;
    }

    let mut context = ScanCtx::new(output, rules);
    if file_metadata.is_reg() {
        context.emit_rel_entry(&[], &file_metadata);
    } else if file_metadata.is_dir() {
        let Some(mut path_buffer) = ByteBuf::new(root_bytes.len() + 256) else {
            return HR_ERR;
        };
        if !path_buffer.push_bytes(root_bytes) {
            return HR_ERR;
        }
        let relative_offset = path_buffer.length;
        if context
            .visited
            .insert(file_metadata.dev(), file_metadata.ino())
            == InsertOutcome::OutOfMemory
        {
            return HR_ERR;
        }
        walk_rel(&mut context, &mut path_buffer, relative_offset, 0);
    } else {
        return HR_ERR;
    }
    if context.failed {
        HR_ERR
    } else if context.truncated {
        HR_TRUNC
    } else {
        context.position as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;

    const DEFAULT_IGNORE_DIRS: &[u8] = b"target\0out\0build\0node_modules\0";
    const DEFAULT_WATCH_EXTS: &[u8] = b"clvr\0clvs\0toml\0rs\0";
    const DEFAULT_WATCH_NAMES: &[u8] = b"clever-toolchain\0";

    fn scan_with_rules(
        root: &std::path::Path,
        ignored_directories: &[u8],
        watched_extensions: &[u8],
        watched_names: &[u8],
        capacity: usize,
    ) -> (u64, Vec<u8>) {
        let root_bytes = root.as_os_str().as_bytes();
        let mut output = vec![0u8; capacity];
        let bytes_written = unsafe {
            hr_fs_scan_tree(
                root_bytes.as_ptr(),
                root_bytes.len() as u64,
                ignored_directories.as_ptr(),
                ignored_directories.len() as u64,
                watched_extensions.as_ptr(),
                watched_extensions.len() as u64,
                watched_names.as_ptr(),
                watched_names.len() as u64,
                output.as_mut_ptr(),
                output.len() as u64,
            )
        };
        (bytes_written, output)
    }

    fn parse_entries(buffer: &[u8]) -> Vec<(String, u64)> {
        let mut entries = Vec::new();
        let mut offset = 0usize;
        while offset < buffer.len() {
            let size = u64::from_le_bytes(buffer[offset + 8..offset + 16].try_into().unwrap());
            let path_length =
                u32::from_le_bytes(buffer[offset + 16..offset + 20].try_into().unwrap()) as usize;
            let relative_path =
                std::str::from_utf8(&buffer[offset + 20..offset + 20 + path_length])
                    .unwrap()
                    .to_string();
            entries.push((relative_path, size));
            offset += 20 + path_length;
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        entries
    }

    #[test]
    fn scan_tree_emits_relative_paths_under_hidden_ancestor_and_filters_extensions() {
        let base = std::env::temp_dir().join(format!(".hidden_hr_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("app");
        let source_directory = root.join("src");
        let ignored = root.join("target");
        fs::create_dir_all(&source_directory).unwrap();
        fs::create_dir_all(&ignored).unwrap();
        fs::write(source_directory.join("main.clvr"), b"fun main() {}").unwrap();
        fs::write(source_directory.join("README.md"), b"ignored non-source").unwrap();
        fs::write(source_directory.join("main.clvr~"), b"ignored backup").unwrap();
        fs::write(ignored.join("skip.clvr"), b"ignored").unwrap();

        let (bytes_written, output) = scan_with_rules(
            &root,
            DEFAULT_IGNORE_DIRS,
            DEFAULT_WATCH_EXTS,
            DEFAULT_WATCH_NAMES,
            4096,
        );
        assert!(bytes_written > 0 && bytes_written != HR_ERR && bytes_written != HR_TRUNC);

        let entries = parse_entries(&output[..bytes_written as usize]);
        assert_eq!(entries, vec![("src/main.clvr".to_string(), 13)]);

        // Parameterized custom rules override defaults (no hardcoded lists in Rust)
        let (custom_bytes_written, custom_output) =
            scan_with_rules(&root, b"src\0", b"clvr\0", b"", 4096);
        assert!(
            custom_bytes_written > 0
                && custom_bytes_written != HR_ERR
                && custom_bytes_written != HR_TRUNC
        );
        let custom_entries = parse_entries(&custom_output[..custom_bytes_written as usize]);
        assert_eq!(custom_entries, vec![("target/skip.clvr".to_string(), 7)]);

        // Empty file filter lists fall back to all non-hidden, non-backup regular files
        let (fallback_bytes_written, fallback_output) =
            scan_with_rules(&root, b"target\0", b"", b"", 4096);
        assert!(
            fallback_bytes_written > 0
                && fallback_bytes_written != HR_ERR
                && fallback_bytes_written != HR_TRUNC
        );
        let fallback_entries = parse_entries(&fallback_output[..fallback_bytes_written as usize]);
        assert_eq!(
            fallback_entries,
            vec![
                ("src/README.md".to_string(), 18),
                ("src/main.clvr".to_string(), 13),
            ]
        );

        // Malformed filter containing `/` is rejected
        let (malformed_result, _) =
            scan_with_rules(&root, b"bad/dir\0", DEFAULT_WATCH_EXTS, b"", 4096);
        assert_eq!(malformed_result, HR_ERR);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_tree_handles_symlinks_and_breaks_cycles() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!("hr_symlink_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let subdirectory = root.join("sub");
        let external_directory = base.join("external");
        let external_nested_directory = base.join("external_dir");
        fs::create_dir_all(&subdirectory).unwrap();
        fs::create_dir_all(&external_directory).unwrap();
        fs::create_dir_all(&external_nested_directory).unwrap();

        fs::write(root.join("real.clvr"), b"real").unwrap();
        fs::write(external_directory.join("ext.clvr"), b"external-content").unwrap();
        fs::write(external_nested_directory.join("nested.clvr"), b"nested").unwrap();

        symlink(
            external_directory.join("ext.clvr"),
            root.join("link_file.clvr"),
        )
        .unwrap();
        symlink(&external_nested_directory, root.join("link_dir")).unwrap();
        symlink(
            external_directory.join("missing.clvr"),
            root.join("broken.clvr"),
        )
        .unwrap();
        symlink(&root, root.join("cycle_root")).unwrap();
        symlink(&subdirectory, subdirectory.join("cycle_self")).unwrap();

        let (bytes_written, output) = scan_with_rules(
            &root,
            DEFAULT_IGNORE_DIRS,
            DEFAULT_WATCH_EXTS,
            DEFAULT_WATCH_NAMES,
            8192,
        );
        assert!(bytes_written > 0 && bytes_written != HR_ERR && bytes_written != HR_TRUNC);

        let entries = parse_entries(&output[..bytes_written as usize]);
        assert_eq!(
            entries,
            vec![
                ("link_dir/nested.clvr".to_string(), 6),
                ("link_file.clvr".to_string(), 16),
                ("real.clvr".to_string(), 4),
            ]
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fs_self_exe_resolves_current_binary_and_detects_truncation() {
        let mut output = [0u8; 4096];
        let length = unsafe { hr_fs_self_exe(output.as_mut_ptr(), output.len() as u64) };
        assert!(length > 0 && length != HR_ERR && length != HR_TRUNC);

        let resolved_path = std::str::from_utf8(&output[..length as usize]).unwrap();
        let expected_path = std::env::current_exe().unwrap();
        assert_eq!(std::path::Path::new(resolved_path), expected_path.as_path());
        assert!(expected_path.is_file());

        // Exact-fit buffer succeeds
        let mut exact_buffer = vec![0u8; length as usize];
        let exact_length =
            unsafe { hr_fs_self_exe(exact_buffer.as_mut_ptr(), exact_buffer.len() as u64) };
        assert_eq!(exact_length, length);
        assert_eq!(exact_buffer.as_slice(), &output[..length as usize]);

        // 1 byte too small returns HR_TRUNC
        let mut short_buffer = vec![0u8; (length as usize).saturating_sub(1)];
        let short_result =
            unsafe { hr_fs_self_exe(short_buffer.as_mut_ptr(), short_buffer.len() as u64) };
        assert_eq!(short_result, HR_TRUNC);

        // Zero-length buffer returns HR_TRUNC
        let zero_result = unsafe { hr_fs_self_exe(ptr::null_mut(), 0) };
        assert_eq!(zero_result, HR_TRUNC);

        // Null pointer with non-zero length returns HR_ERR
        let null_result = unsafe { hr_fs_self_exe(ptr::null_mut(), 16) };
        assert_eq!(null_result, HR_ERR);
    }
}
