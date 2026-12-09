//! `std::fs` handlers for file operations.
//!
//! Each function operates on a [`std::path::Path`] and returns a typed result or
//! a [`PosixError`]. Filesystem errors are mapped via
//! [`crate::fs::posix::io_error_to_posix`].
//!
//! Unix-specific metadata (`mode`, `nlink`, `dev`, `ino`, `uid`, `gid`,
//! `ctime`) is gated with `#[cfg(unix)]`; a `#[cfg(not(unix))]` fallback
//! returns zeros so the crate still compiles on non-Unix targets.
//! The primary supported target is Linux.
//!
//! ## No-sandbox escape hatch
//!
//! [`cwd_raw`] returns the raw process CWD without sandbox-rooting.

use std::path::{Path, PathBuf};

use dreamvm_core_heap::region::{TrackedBinVec, alloc_tracked_bin_vec};
use erly_inspect::file::{Access, FileInfo, FileTime, FileTimeFormat, FileType, PosixError};

use crate::fs::posix::io_error_to_posix;

// ---------------------------------------------------------------------------
// Read surface
// ---------------------------------------------------------------------------

/// Result of a non-blocking Linux regular-file open probe.
#[cfg(target_os = "linux")]
pub(crate) enum NonBlockingOpen {
    /// Regular file opened without blocking on disk or FIFO open.
    Regular { file: std::fs::File, size: u64 },
    /// Definitive cached VFS error (`EISDIR`, `ENOENT`, `EACCES`, `ENOTDIR`, `ELOOP`, `ENAMETOOLONG`).
    Err(PosixError),
    /// Dcache miss, non-regular inode (FIFO/device/socket), or unsupported kernel:
    /// punt to the dirty I/O pool.
    Punt,
}

#[cfg(not(target_os = "linux"))]
pub(crate) enum NonBlockingOpen {
    Regular { file: std::fs::File, size: u64 },
    Err(PosixError),
    Punt,
}

/// Result of a non-blocking Linux whole-file read attempt.
pub(crate) enum NonBlockingReadFile {
    /// Full file read (or definitive error) completed inline without blocking.
    Done(Result<TrackedBinVec, PosixError>),
    /// Opened a regular file and read `partial` bytes before hitting `EAGAIN`/`EOPNOTSUPP`;
    /// finish on the dirty I/O pool without re-opening.
    Continue {
        file: std::fs::File,
        partial: TrackedBinVec,
    },
    /// Dcache miss, non-regular inode (FIFO/device/socket), or unsupported kernel:
    /// open and read on the dirty I/O pool.
    Punt,
}

/// Probes `path` on Linux without blocking the scheduler or touching FIFO open semantics:
///
/// 1. `openat2(CWD, path, O_PATH | O_CLOEXEC, RESOLVE_CACHED)` never invokes `f_op->open`
///    and returns `EAGAIN` immediately on any dcache miss.
/// 2. `statx(&path_fd, "", AT_EMPTY_PATH | AT_STATX_DONT_SYNC, TYPE | SIZE)` rejects
///    directories (`EISDIR`) inline and punts any non-regular inode (FIFO, socket, device)
///    to the dirty I/O pool before any `O_RDONLY` open occurs.
/// 3. Reopens the pinned regular-file inode through `/proc/self/fd/<fd>` (eliminating
///    path-replacement TOCTOU races with FIFOs) and verifies `fstat` is still `S_ISREG`.
#[cfg(target_os = "linux")]
pub(crate) fn try_open_regular_nonblocking(path: &Path) -> NonBlockingOpen {
    use std::os::fd::AsRawFd;

    use rustix::fs::{
        AtFlags, CWD, FileType as OsFileType, Mode, OFlags, ResolveFlags, StatxFlags,
    };
    use rustix::io::Errno;

    use crate::fs::posix::rustix_errno_to_posix;

    if path.as_os_str().is_empty() {
        return NonBlockingOpen::Err(PosixError::Enoent);
    }

    let path_fd = match rustix::fs::openat2(
        CWD,
        path,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::CACHED,
    ) {
        Ok(fd) => fd,
        Err(
            err @ (Errno::NOENT | Errno::NOTDIR | Errno::ACCESS | Errno::NAMETOOLONG | Errno::LOOP),
        ) => return NonBlockingOpen::Err(rustix_errno_to_posix(err)),
        Err(_) => return NonBlockingOpen::Punt,
    };

    let stx = match rustix::fs::statx(
        &path_fd,
        c"",
        AtFlags::EMPTY_PATH | AtFlags::STATX_DONT_SYNC,
        StatxFlags::TYPE | StatxFlags::SIZE,
    ) {
        Ok(stx) => stx,
        Err(_) => return NonBlockingOpen::Punt,
    };
    if (stx.stx_mask & StatxFlags::TYPE.bits()) == 0 {
        return NonBlockingOpen::Punt;
    }
    match OsFileType::from_raw_mode(u32::from(stx.stx_mode)) {
        OsFileType::Directory => return NonBlockingOpen::Err(PosixError::Eisdir),
        OsFileType::RegularFile => {}
        _ => return NonBlockingOpen::Punt,
    }

    // Reopen the pinned regular-file inode via `/proc/self/fd/<fd>` without heap allocation.
    let mut proc_buf = [0u8; 32];
    let prefix = b"/proc/self/fd/";
    proc_buf[..prefix.len()].copy_from_slice(prefix);
    let mut fd_num = path_fd.as_raw_fd();
    if fd_num < 0 {
        return NonBlockingOpen::Punt;
    }
    let mut digits = [0u8; 16];
    let mut dlen = 0usize;
    if fd_num == 0 {
        digits[0] = b'0';
        dlen = 1;
    } else {
        while fd_num > 0 {
            digits[dlen] = b'0' + (fd_num % 10) as u8;
            fd_num /= 10;
            dlen += 1;
        }
        digits[..dlen].reverse();
    }
    let total_len = prefix.len() + dlen;
    proc_buf[prefix.len()..total_len].copy_from_slice(&digits[..dlen]);
    let proc_path = &proc_buf[..total_len];

    let file_fd = match rustix::fs::openat2(
        CWD,
        proc_path,
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::empty(),
    ) {
        Ok(fd) => fd,
        Err(_) => return NonBlockingOpen::Punt,
    };
    drop(path_fd);

    let st = match rustix::fs::fstat(&file_fd) {
        Ok(st) => st,
        Err(_) => return NonBlockingOpen::Punt,
    };
    if OsFileType::from_raw_mode(st.st_mode) != OsFileType::RegularFile {
        return NonBlockingOpen::Punt;
    }
    let size = if (stx.stx_mask & StatxFlags::SIZE.bits()) != 0 {
        stx.stx_size
    } else {
        st.st_size.max(0) as u64
    };
    NonBlockingOpen::Regular {
        file: std::fs::File::from(file_fd),
        size,
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn try_open_regular_nonblocking(_path: &Path) -> NonBlockingOpen {
    NonBlockingOpen::Punt
}

/// Attempts a full non-blocking Linux regular-file read via `openat2(RESOLVE_CACHED)`
/// + `statx` + `preadv2(RWF_NOWAIT)` directly into a `TrackedBinVec`.
#[cfg(target_os = "linux")]
pub(crate) fn try_read_file_nonblocking(path: &Path, max_bytes: usize) -> NonBlockingReadFile {
    use rustix::io::{Errno, ReadWriteFlags};

    use crate::fs::posix::rustix_errno_to_posix;

    let (file, size) = match try_open_regular_nonblocking(path) {
        NonBlockingOpen::Regular { file, size } => (file, size),
        NonBlockingOpen::Err(e) => return NonBlockingReadFile::Done(Err(e)),
        NonBlockingOpen::Punt => return NonBlockingReadFile::Punt,
    };
    if size > max_bytes as u64 {
        return NonBlockingReadFile::Done(Err(PosixError::Enomem));
    }
    let initial_cap = usize::try_from(size).unwrap_or(0).min(max_bytes);
    if !check_tracked_bin_quota(initial_cap) {
        return NonBlockingReadFile::Done(Err(PosixError::Enomem));
    }
    let mut buf = alloc_tracked_bin_vec(&[], initial_cap);
    let mut offset = 0usize;

    loop {
        if offset > max_bytes {
            return NonBlockingReadFile::Done(Err(PosixError::Enomem));
        }
        let hint_left = initial_cap.saturating_sub(offset);
        if hint_left > 0 {
            let chunk = hint_left.min(max_bytes.saturating_add(1).saturating_sub(offset));
            buf.resize(offset + chunk, 0);
            let res = rustix::io::preadv2(
                &file,
                &mut [std::io::IoSliceMut::new(&mut buf[offset..])],
                offset as u64,
                ReadWriteFlags::NOWAIT,
            );
            match res {
                Ok(0) => {
                    buf.truncate(offset);
                    return NonBlockingReadFile::Done(Ok(buf));
                }
                Ok(n) => {
                    offset += n;
                    buf.truncate(offset);
                    if offset > max_bytes {
                        return NonBlockingReadFile::Done(Err(PosixError::Enomem));
                    }
                }
                Err(Errno::INTR) => {
                    buf.truncate(offset);
                }
                Err(Errno::AGAIN | Errno::OPNOTSUPP | Errno::NOSYS) => {
                    buf.truncate(offset);
                    return NonBlockingReadFile::Continue { file, partial: buf };
                }
                Err(err) => {
                    return NonBlockingReadFile::Done(Err(rustix_errno_to_posix(err)));
                }
            }
        } else {
            // Probe EOF with a stack buffer so exact-size regular files never
            // reallocate `buf` (preserving zero-copy `TrackedBinBox::from(buf)`).
            let mut probe = [0u8; 64];
            let res = rustix::io::preadv2(
                &file,
                &mut [std::io::IoSliceMut::new(&mut probe)],
                offset as u64,
                ReadWriteFlags::NOWAIT,
            );
            match res {
                Ok(0) => return NonBlockingReadFile::Done(Ok(buf)),
                Ok(n) => {
                    if offset.saturating_add(n) > max_bytes {
                        return NonBlockingReadFile::Done(Err(PosixError::Enomem));
                    }
                    if buf.len().saturating_add(n) > buf.capacity() && !check_tracked_bin_quota(n) {
                        return NonBlockingReadFile::Done(Err(PosixError::Enomem));
                    }
                    buf.extend_from_slice(&probe[..n]);
                    offset += n;
                    // File grew past `stx_size` or is a 0-size virtual regular file (e.g. `/proc`):
                    // read remaining chunks in 64 KiB steps.
                    let remaining_limit = max_bytes.saturating_add(1).saturating_sub(offset);
                    if remaining_limit == 0 {
                        return NonBlockingReadFile::Done(Err(PosixError::Enomem));
                    }
                    let grow = remaining_limit.min(64 * 1024);
                    buf.resize(offset + grow, 0);
                    match rustix::io::preadv2(
                        &file,
                        &mut [std::io::IoSliceMut::new(&mut buf[offset..])],
                        offset as u64,
                        ReadWriteFlags::NOWAIT,
                    ) {
                        Ok(0) => {
                            buf.truncate(offset);
                            return NonBlockingReadFile::Done(Ok(buf));
                        }
                        Ok(more) => {
                            offset += more;
                            buf.truncate(offset);
                            if offset > max_bytes {
                                return NonBlockingReadFile::Done(Err(PosixError::Enomem));
                            }
                        }
                        Err(Errno::INTR) => {
                            buf.truncate(offset);
                        }
                        Err(Errno::AGAIN | Errno::OPNOTSUPP | Errno::NOSYS) => {
                            buf.truncate(offset);
                            return NonBlockingReadFile::Continue { file, partial: buf };
                        }
                        Err(err) => {
                            return NonBlockingReadFile::Done(Err(rustix_errno_to_posix(err)));
                        }
                    }
                }
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN | Errno::OPNOTSUPP | Errno::NOSYS) => {
                    return NonBlockingReadFile::Continue { file, partial: buf };
                }
                Err(err) => {
                    return NonBlockingReadFile::Done(Err(rustix_errno_to_posix(err)));
                }
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn try_read_file_nonblocking(_path: &Path, _max_bytes: usize) -> NonBlockingReadFile {
    NonBlockingReadFile::Punt
}

#[inline]
fn check_tracked_bin_quota(bytes: usize) -> bool {
    if bytes == 0 {
        return true;
    }
    let allowed = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
        acct.enforce_binary_bytes(bytes)
    });
    if allowed.is_some() {
        dreamvm_core_heap::quota::flush_thread_pending_reservations();
    }
    allowed != Some(false)
}

/// Finishes reading an already-opened regular `file` starting after `partial` bytes
/// into the same `TrackedBinVec` on a dirty worker.
pub(crate) fn finish_read_file_handle_tracked(
    mut file: std::fs::File,
    mut buf: TrackedBinVec,
    max_bytes: usize,
) -> Result<TrackedBinVec, PosixError> {
    use std::io::{Read, Seek, SeekFrom};

    if buf.len() > max_bytes {
        return Err(PosixError::Enomem);
    }
    if !buf.is_empty() {
        file.seek(SeekFrom::Start(buf.len() as u64))
            .map_err(|e| io_error_to_posix(&e))?;
    }
    let remaining = (max_bytes - buf.len()) as u64;
    let limit = remaining.saturating_add(1);
    let mut reader = file.take(limit);
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut chunk).map_err(|e| io_error_to_posix(&e))?;
        if n == 0 {
            break;
        }
        if buf.len().saturating_add(n) > max_bytes {
            return Err(PosixError::Enomem);
        }
        if buf.len().saturating_add(n) > buf.capacity() && !check_tracked_bin_quota(n) {
            return Err(PosixError::Enomem);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

/// Read the full contents of `path` directly into a `TrackedBinVec`, rejecting files
/// larger than `max_bytes` with [`PosixError::Enomem`].
pub(crate) fn read_file_bounded_tracked(
    path: &Path,
    max_bytes: usize,
) -> Result<TrackedBinVec, PosixError> {
    let file = std::fs::File::open(path).map_err(|e| io_error_to_posix(&e))?;
    let initial_cap = match file.metadata() {
        Ok(meta) => {
            if meta.is_dir() {
                return Err(PosixError::Eisdir);
            }
            if meta.is_file() && meta.len() > max_bytes as u64 {
                return Err(PosixError::Enomem);
            }
            usize::try_from(meta.len()).unwrap_or(0).min(max_bytes)
        }
        Err(_) => 0,
    };
    if !check_tracked_bin_quota(initial_cap) {
        return Err(PosixError::Enomem);
    }
    let buf = alloc_tracked_bin_vec(&[], initial_cap);
    finish_read_file_handle_tracked(file, buf, max_bytes)
}

/// Read the full contents of `path`, rejecting files larger than `max_bytes`
/// with [`PosixError::Enomem`] before materializing more than `max_bytes + 1`
/// bytes.
///
/// Reference: `prim_file:read_file/1` -> `prim_file_nif.c:efile_readfile`.
#[cfg(any(not(unix), test))]
pub(crate) fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, PosixError> {
    let file = std::fs::File::open(path).map_err(|e| io_error_to_posix(&e))?;
    read_file_handle_bounded(file, max_bytes)
}

/// Read the full contents of an already-opened `file`, rejecting payloads
/// larger than `max_bytes` with [`PosixError::Enomem`].
pub(crate) fn read_file_handle_bounded(
    file: std::fs::File,
    max_bytes: usize,
) -> Result<Vec<u8>, PosixError> {
    use std::io::Read;

    let initial_cap = match file.metadata() {
        Ok(meta) => {
            if meta.is_dir() {
                return Err(PosixError::Eisdir);
            }
            if meta.is_file() && meta.len() > max_bytes as u64 {
                return Err(PosixError::Enomem);
            }
            usize::try_from(meta.len()).unwrap_or(0).min(max_bytes)
        }
        Err(_) => 0,
    };
    let mut buf = Vec::with_capacity(initial_cap);
    let limit = (max_bytes as u64).saturating_add(1);
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| io_error_to_posix(&e))?;
    if buf.len() > max_bytes {
        return Err(PosixError::Enomem);
    }
    Ok(buf)
}

/// Stat `path` (follows symlinks), rendering times per `time_format`.
///
/// `time_format` controls the `atime` / `mtime` / `ctime` representation,
/// matching the `{time, T}` option of `prim_file:read_file_info/2`
/// (`Posix` -> integer seconds; `Local` / `Universal` -> calendar tuple).
///
/// Reference: `prim_file:read_file_info/1` -> `prim_file_nif.c:efile_fileinfo`
/// using `efile_getpathinfo` (stat, not lstat).
pub fn read_file_info(path: &Path, time_format: FileTimeFormat) -> Result<FileInfo, PosixError> {
    let meta = std::fs::metadata(path).map_err(|e| io_error_to_posix(&e))?;
    Ok(metadata_to_file_info(&meta, time_format))
}

/// Read metadata from an open file handle, rendering times per `time_format`.
///
/// Unlike [`read_file_info`], this operation does not resolve a path again.
/// On Unix it therefore continues to describe a file after its directory
/// entry has been unlinked, with the link count reported as zero.
///
/// This is the filesystem seam needed to serve OTP's
/// `file:read_file_info/1` operation on an already-open file device. It does
/// not duplicate or take ownership of `file`.
pub fn read_handle_info(
    file: &std::fs::File,
    time_format: FileTimeFormat,
) -> Result<FileInfo, PosixError> {
    let meta = file.metadata().map_err(|e| io_error_to_posix(&e))?;
    Ok(metadata_to_file_info(&meta, time_format))
}

/// Lstat `path` (does not follow symlinks), rendering times per `time_format`.
///
/// See [`read_file_info`] for the `time_format` semantics.
///
/// Reference: `prim_file:read_link_info/1` -> `prim_file_nif.c:efile_fileinfo`
/// using `efile_getpathinfo` with lstat flag.
pub fn read_link_info(path: &Path, time_format: FileTimeFormat) -> Result<FileInfo, PosixError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| io_error_to_posix(&e))?;
    Ok(metadata_to_file_info(&meta, time_format))
}

/// Read the raw bytes of the target path of a symbolic link at `path`.
///
/// Returns the target as raw OS bytes. The caller is responsible for
/// deciding how to handle non-UTF-8 sequences (skip, binary, or `einval`),
/// matching OTP's `prim_file:read_link/1` / `read_link_all/1` distinction.
///
/// On Unix the raw bytes are obtained via `OsStrExt::as_bytes` so no
/// encoding is applied. On non-Unix targets, `to_string_lossy().into_bytes()`
/// is used as a best-effort fallback (raw-bytes faithfulness is a Unix
/// concern; the primary supported target is Linux).
///
/// Reference: `prim_file:read_link/1` -> `prim_file_nif.c:efile_readlink`.
pub fn read_link(path: &Path) -> Result<Vec<u8>, PosixError> {
    let target = std::fs::read_link(path).map_err(|e| io_error_to_posix(&e))?;
    Ok(os_str_to_bytes(target.as_os_str()))
}

/// List the entries in directory `path` as raw OS name bytes.
///
/// This is the *shared* raw lister behind both `{list_dir, _}` and
/// `{list_dir_all, _}`. It returns every entry's file name (not full path) as
/// a raw byte sequence with no UTF-8 filtering applied -- that classification
/// is the encoding layer's job, not this function's. The two requests differ
/// only in how the encoder treats an undecodable name:
///
/// - `{list_dir, _}` -> `encoding::encode_list_dir_ok`, which **skips**
///   entries whose bytes are not valid UTF-8 (matching OTP
///   `prim_file:list_dir_1(_, SkipInvalid=true)` -> `list_dir_convert`
///   under the default `+fnu` UTF-8 filename heuristic).
/// - `{list_dir_all, _}` -> `encoding::encode_list_dir_all_ok`, which
///   **keeps** undecodable entries as a `Term::Binary` of the raw bytes
///   (matching `prim_file:list_dir_1(_, SkipInvalid=false)`).
///
/// Keeping the raw bytes here (rather than skipping early) is what lets the
/// single lister feed both shapes; the `+fnu` skip is therefore an
/// encoding-layer concern, end-to-end-tested in `tests/host_tests.rs`
/// (`list_dir_skips_non_utf8_names` / `list_dir_all_includes_non_utf8_names_as_binary`).
///
/// On Unix the raw bytes come from `OsStrExt::as_bytes` on each entry's
/// `file_name()`; no encoding loss. On non-Unix targets,
/// `to_string_lossy().into_bytes()` is used as a best-effort fallback.
///
/// The order is filesystem-order (undefined, consistent with OTP's
/// `prim_file:list_dir`).
///
/// Reference: `prim_file:list_dir/1` -> `prim_file_nif.c:efile_listdir`.
///
/// An error while reading the entries fails the listing. `efile_list_dir` reads
/// `NULL` from `readdir` as the end of the directory and answers the names
/// collected so far as a success, whether that `NULL` is the end or an error;
/// DREAM reports the error instead of a silently truncated listing.
///
/// Reading stops once `max_entries + 1` names are collected, which is enough for the
/// caller to see the listing exceeds its limit without the host directory being
/// read to its end.
pub fn list_dir(path: &Path, max_entries: usize) -> Result<Vec<Vec<u8>>, PosixError> {
    let rd = std::fs::read_dir(path).map_err(|e| io_error_to_posix(&e))?;
    let mut names = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| io_error_to_posix(&e))?;
        names.push(os_str_to_bytes(&entry.file_name()));
        if names.len() > max_entries {
            break;
        }
    }
    Ok(names)
}

// ---------------------------------------------------------------------------
// CWD -- no-sandbox helper
// ---------------------------------------------------------------------------

/// Return the raw process working directory without sandbox-rooting.
///
/// Maps directly to `std::env::current_dir()` -- same semantics as POSIX
/// `getcwd(3)`, which is what `prim_file_nif.c` calls on the C BEAM side.
///
/// # Errors
///
/// Returns a `std::io::Error` if the current directory cannot be determined
/// (e.g. the directory has been deleted, or a permission error on Linux).
pub fn cwd_raw() -> std::io::Result<PathBuf> {
    std::env::current_dir()
}

/// Convert an `OsStr` to its raw byte representation.
///
/// On Unix: uses `OsStrExt::as_bytes` -- zero-copy, no encoding applied.
/// On non-Unix: uses `to_string_lossy().into_owned().into_bytes()` as a
/// best-effort fallback. Raw-bytes faithfulness for non-UTF-8 names is a
/// Unix concern; the primary supported target is Linux.
fn os_str_to_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        s.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        s.to_string_lossy().into_owned().into_bytes()
    }
}

// ---------------------------------------------------------------------------
// Write surface
// ---------------------------------------------------------------------------

/// Create directory at `path` (non-recursive, single component).
///
/// Reference: `prim_file:make_dir/1` -> `prim_file_nif.c:efile_mkdir`.
pub fn make_dir(path: &Path) -> Result<(), PosixError> {
    std::fs::create_dir(path).map_err(|e| io_error_to_posix(&e))
}

/// Remove an empty directory at `path`.
///
/// Reference: `prim_file:del_dir/1` -> `unix_prim_file.c:efile_del_dir`.
///
/// OTP's `efile_del_dir` does not surface the raw `rmdir(2)` errno verbatim:
/// it maps `ENOTEMPTY -> EEXIST` (a historical BEAM quirk -- `file:del_dir/1`
/// on a non-empty directory returns `{error, eexist}`, not `enotempty`), and
/// then, if the path is the current working directory (same inode + device as
/// `.`), it returns `EINVAL` instead. We mirror both remaps so the posix atom
/// matches C BEAM exactly. (`unix_prim_file.c:1004-1031`.)
pub fn del_dir(path: &Path) -> Result<(), PosixError> {
    let Err(e) = std::fs::remove_dir(path) else {
        return Ok(());
    };
    let mut posix = io_error_to_posix(&e);
    // ENOTEMPTY -> EEXIST.
    if posix.to_atom_str() == "enotempty" {
        posix = PosixError::Eexist;
    }
    // EEXIST and the path is the cwd -> EINVAL.
    if posix == PosixError::Eexist && is_cwd(path) {
        posix = PosixError::Einval;
    }
    Err(posix)
}

/// `true` if `path` resolves to the current working directory.
///
/// On Unix, compares the `(device, inode)` identity of `path` and `.` -- the
/// test OTP's `efile_del_dir` performs before downgrading `EEXIST` to
/// `EINVAL`. On non-Unix targets, compares canonicalized paths.
fn is_cwd(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(path), std::fs::metadata(".")) {
            (Ok(p), Ok(cwd)) => p.dev() == cwd.dev() && p.ino() == cwd.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (
            std::fs::canonicalize(path),
            std::env::current_dir().and_then(std::fs::canonicalize),
        ) {
            (Ok(p), Ok(cwd)) => p == cwd,
            _ => false,
        }
    }
}

/// Remove the file at `path`.
///
/// Reference: `prim_file:delete/1` -> `unix_prim_file.c:efile_del_file`.
///
/// Like `del_dir`/`rename`, OTP's `efile_del_file` remaps one Linux errno: an
/// `unlink` of a directory sets `EISDIR` on Linux, but OTP downgrades it to
/// `EPERM` (the POSIX `remove()`-on-directory error). We mirror it so the posix
/// atom matches C BEAM. (`unix_prim_file.c` `efile_del_file`, EISDIR -> EPERM.)
pub fn delete(path: &Path) -> Result<(), PosixError> {
    let Err(e) = std::fs::remove_file(path) else {
        return Ok(());
    };
    let posix = io_error_to_posix(&e);
    if posix == PosixError::Eisdir {
        return Err(PosixError::Eperm);
    }
    Err(posix)
}

/// Rename / move `from` to `to`.
///
/// Reference: `prim_file:rename/2` -> `unix_prim_file.c:efile_rename`.
///
/// Like `del_dir`, OTP's `efile_rename` remaps `ENOTEMPTY -> EEXIST` (renaming
/// onto a non-empty target directory returns `{error, eexist}`, not
/// `enotempty`) and renaming `/` to `EINVAL` (an Alpha/Linux errno quirk). We
/// mirror both so the posix atom matches C BEAM. (`unix_prim_file.c` lines
/// `efile_rename`.)
pub fn rename(from: &Path, to: &Path) -> Result<(), PosixError> {
    let Err(e) = std::fs::rename(from, to) else {
        return Ok(());
    };
    let posix = io_error_to_posix(&e);
    if posix.to_atom_str() == "enotempty" {
        return Err(PosixError::Eexist);
    }
    if from == Path::new("/") {
        return Err(PosixError::Einval);
    }
    Err(posix)
}

/// Create a symbolic link `new` pointing to `existing`.
///
/// Unix-only. On non-Unix platforms this is a no-op that returns `Enotsup`.
///
/// Reference: `prim_file:make_symlink/2` -> `prim_file_nif.c:efile_symlink`.
pub fn make_symlink(existing: &Path, new: &Path) -> Result<(), PosixError> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(existing, new).map_err(|e| io_error_to_posix(&e))
    }
    #[cfg(not(unix))]
    {
        let _ = (existing, new);
        Err(PosixError::Enotsup)
    }
}

/// Create a hard link `new` pointing to `existing`.
///
/// Reference: `prim_file:make_link/2` -> `prim_file_nif.c:efile_link`.
pub fn make_link(existing: &Path, new: &Path) -> Result<(), PosixError> {
    std::fs::hard_link(existing, new).map_err(|e| io_error_to_posix(&e))
}

// ---------------------------------------------------------------------------
// Metadata -> FileInfo
// ---------------------------------------------------------------------------

/// Convert `std::fs::Metadata` to a `FileInfo`, rendering times per
/// `time_format`.
///
/// Times follow the `{time, T}` option of `prim_file:read_file_info/2`:
/// - [`FileTimeFormat::Posix`] -> [`FileTime::Posix`] (integer seconds, as
///   `prim_file_nif.c`'s `enif_make_int64` emits before `adjust_times`).
/// - [`FileTimeFormat::Universal`] / [`FileTimeFormat::Local`] ->
///   [`FileTime::Calendar`] -- the `{{Y,M,D},{H,Mi,S}}` broken-down time
///   `adjust_times` / `from_posix_seconds` produce on the client side.
///
/// On Unix, access is derived from `st_mode`, `st_uid`, and `st_gid` against
/// the process's effective UID/GID (matching OTP's `efile_read_handle_info` in
/// `erts/emulator/nifs/unix/unix_prim_file.c`), timestamps read `st_atime`,
/// `st_mtime`, and `st_ctime` directly, and `links`, `major_device`,
/// `minor_device` (`st_rdev`), and `inode` narrow to `u32` (matching OTP's
/// `Uint32` fields in `erts/emulator/nifs/common/prim_file_nif.h`).
fn metadata_to_file_info(meta: &std::fs::Metadata, time_format: FileTimeFormat) -> FileInfo {
    let size = meta.len();
    let file_type = classify_file_type(meta);

    #[cfg(unix)]
    let (access, atime, mtime, ctime, mode, links, major_device, minor_device, inode, uid, gid) = {
        use std::os::unix::fs::MetadataExt;
        let access = unix_mode_access(meta.mode(), meta.uid(), meta.gid());
        let atime = posix_to_file_time(clamp_to_otp_filetime(meta.atime()), time_format);
        let mtime = posix_to_file_time(clamp_to_otp_filetime(meta.mtime()), time_format);
        let ctime = posix_to_file_time(clamp_to_otp_filetime(meta.ctime()), time_format);
        (
            access,
            atime,
            mtime,
            ctime,
            meta.mode(),
            otp_u32_field(meta.nlink()),
            u64::from(otp_u32_field(meta.dev())),
            u64::from(otp_u32_field(meta.rdev())),
            u64::from(otp_u32_field(meta.ino())),
            meta.uid(),
            meta.gid(),
        )
    };
    #[cfg(not(unix))]
    let (access, atime, mtime, ctime, mode, links, major_device, minor_device, inode, uid, gid) = {
        let access = if meta.permissions().readonly() {
            Access::Read
        } else {
            Access::ReadWrite
        };
        let atime = optional_time_to_file_time(meta.accessed().ok(), time_format);
        let mtime = optional_time_to_file_time(meta.modified().ok(), time_format);
        let ctime = posix_to_file_time(0, time_format);
        (
            access, atime, mtime, ctime, 0u32, 1u32, 0u64, 0u64, 0u64, 0u32, 0u32,
        )
    };

    FileInfo {
        size: Some(size),
        file_type: Some(file_type),
        access: Some(access),
        atime: Some(atime),
        mtime: Some(mtime),
        ctime: Some(ctime),
        mode: Some(mode),
        links: Some(links),
        major_device: Some(major_device),
        minor_device: Some(minor_device),
        inode: Some(inode),
        uid: Some(uid),
        gid: Some(gid),
    }
}

/// Derive OTP's four-way handle [`Access`] from Unix `st_mode`, `st_uid`, and
/// `st_gid` against the process's effective UID/GID, matching
/// `efile_read_handle_info` in `erts/emulator/nifs/unix/unix_prim_file.c`.
#[cfg(unix)]
pub(crate) fn unix_mode_access(mode: impl Into<u32>, uid: u32, gid: u32) -> Access {
    let mode = mode.into();
    let (read_bit, write_bit) = if uid == rustix::process::geteuid().as_raw() {
        (0o400, 0o200)
    } else if gid == rustix::process::getegid().as_raw() {
        (0o040, 0o020)
    } else {
        (0o004, 0o002)
    };
    match (mode & read_bit != 0, mode & write_bit != 0) {
        (true, true) => Access::ReadWrite,
        (true, false) => Access::Read,
        (false, true) => Access::Write,
        (false, false) => Access::None,
    }
}

/// Narrow a Unix metadata counter or identifier (`st_nlink`, `st_dev`,
/// `st_rdev`, `st_ino`) to OTP's `Uint32` field width in `prim_file_nif.h`.
#[cfg(unix)]
pub(crate) const fn otp_u32_field(value: u64) -> u32 {
    value as u32
}

/// Build a [`FileInfo`] directly from a `rustix::fs::Stat` record (e.g. from
/// `statat` or `fstat` against a confined capability directory descriptor),
/// matching [`metadata_to_file_info`] on Unix.
// `rustix::fs::Stat` field widths vary across Unix targets (`st_nlink` is `u64`
// on x86_64-linux, `u32` on aarch64-linux, `u16` on macOS; `st_mode` is `u16`
// and `st_dev`/`st_rdev` are `i32` on macOS).
#[cfg(unix)]
#[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
pub(crate) fn unix_stat_to_file_info(
    st: &rustix::fs::Stat,
    time_format: FileTimeFormat,
) -> FileInfo {
    let mode = u32::from(st.st_mode);
    let file_type = match rustix::fs::FileType::from_raw_mode(st.st_mode) {
        rustix::fs::FileType::Symlink => FileType::Symlink,
        rustix::fs::FileType::Directory => FileType::Directory,
        rustix::fs::FileType::RegularFile => FileType::Regular,
        rustix::fs::FileType::BlockDevice | rustix::fs::FileType::CharacterDevice => {
            FileType::Device
        }
        _ => FileType::Other,
    };
    let size = u64::try_from(st.st_size).unwrap_or(0);
    let access = unix_mode_access(mode, st.st_uid, st.st_gid);
    let atime = posix_to_file_time(clamp_to_otp_filetime(st.st_atime), time_format);
    let mtime = posix_to_file_time(clamp_to_otp_filetime(st.st_mtime), time_format);
    let ctime = posix_to_file_time(clamp_to_otp_filetime(st.st_ctime), time_format);

    FileInfo {
        size: Some(size),
        file_type: Some(file_type),
        access: Some(access),
        atime: Some(atime),
        mtime: Some(mtime),
        ctime: Some(ctime),
        mode: Some(mode),
        links: Some(otp_u32_field(u64::from(st.st_nlink))),
        major_device: Some(u64::from(otp_u32_field(st.st_dev as u64))),
        minor_device: Some(u64::from(otp_u32_field(st.st_rdev as u64))),
        inode: Some(u64::from(otp_u32_field(st.st_ino))),
        uid: Some(st.st_uid),
        gid: Some(st.st_gid),
    }
}

/// Format an optional [`std::time::SystemTime`] in the requested
/// [`FileTimeFormat`], preserving the requested representation when the
/// timestamp is unavailable (substituting POSIX epoch `0`).
#[cfg(any(not(unix), test))]
fn optional_time_to_file_time(
    t: Option<std::time::SystemTime>,
    time_format: FileTimeFormat,
) -> FileTime {
    let secs = system_time_to_posix(t).unwrap_or(0);
    posix_to_file_time(clamp_to_otp_filetime(secs), time_format)
}

/// Classify the `FileType` from `Metadata`.
///
/// For `symlink_metadata` results, `is_symlink()` can be true. For `metadata`
/// results (stat, follows symlinks) it is always false.
fn classify_file_type(meta: &std::fs::Metadata) -> FileType {
    let ft = meta.file_type();
    if ft.is_symlink() {
        return FileType::Symlink;
    }
    if ft.is_dir() {
        return FileType::Directory;
    }
    if ft.is_file() {
        return FileType::Regular;
    }
    // Unix: block device, char device -> Device; fifo, socket -> Other.
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if ft.is_block_device() || ft.is_char_device() {
            return FileType::Device;
        }
        if ft.is_fifo() || ft.is_socket() {
            return FileType::Other;
        }
    }
    FileType::Other
}

/// Convert a `SystemTime` to POSIX seconds (`i64`), flooring sub-second
/// fractions toward negative infinity so pre-epoch timestamps match Unix
/// `struct timespec` (`tv_sec`, non-negative `tv_nsec`).
#[cfg(any(not(unix), test))]
fn system_time_to_posix(t: Option<std::time::SystemTime>) -> Option<i64> {
    let t = t?;
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => Some(i64::try_from(d.as_secs()).unwrap_or(i64::MAX)),
        Err(e) => {
            let d = e.duration();
            let total = d.as_secs().saturating_add(u64::from(d.subsec_nanos() > 0));
            Some(i64::try_from(total).map_or(i64::MIN, |n| -n))
        }
    }
}

/// The smallest POSIX-second value OTP's `prim_file` NIF emits, corresponding
/// to `{{1902,1,1},{0,0,0}}` UTC. Below this, calendar-tuple conversion
/// loses round-trippability and OTP clamps unconditionally.
///
/// Reference: `erts/emulator/nifs/common/prim_file_nif.h` line 100
/// (`EFILE_MIN_FILETIME`).
const EFILE_MIN_FILETIME: i64 = -2_145_916_800;

/// The largest POSIX-second value OTP's `prim_file` NIF emits, corresponding
/// to `{{9999,12,31},{23,59,59}}` UTC.
///
/// Reference: `erts/emulator/nifs/common/prim_file_nif.h` line 105
/// (`EFILE_MAX_FILETIME`).
const EFILE_MAX_FILETIME: i64 = 253_402_300_799;

/// Clamp a POSIX-second value to the inclusive range OTP's `prim_file` NIF
/// guarantees in `#file_info{}` replies.
///
/// `prim_file_nif.c` (`build_file_info`, lines 996-1017) wraps every
/// `a_time` / `m_time` / `c_time` field in
/// `MIN(EFILE_MAX_FILETIME, MAX(EFILE_MIN_FILETIME, ...))` before passing
/// the value to `enif_make_int64`, so that the client-side calendar-tuple
/// conversion in `file.erl` is always defined. Without this clamp, a
/// filesystem that exposes a wildly out-of-range mtime (corrupt inode,
/// far-future timestamp) would surface a value the OTP client cannot
/// translate into a `{{Y,M,D},{H,Mi,S}}` tuple.
fn clamp_to_otp_filetime(seconds: i64) -> i64 {
    seconds.clamp(EFILE_MIN_FILETIME, EFILE_MAX_FILETIME)
}

/// Render a clamped POSIX-second value as a [`FileTime`] in the requested
/// format, mirroring OTP `prim_file:adjust_times/2`.
///
/// - [`FileTimeFormat::Posix`] -> [`FileTime::Posix`] (raw seconds; OTP's
///   `adjust_times(FileInfo, posix)` returns the integer unchanged).
/// - [`FileTimeFormat::Universal`] -> [`FileTime::Calendar`] in UTC, via
///   `chrono::Utc` (mirrors `erlang:posixtime_to_universaltime/1`).
/// - [`FileTimeFormat::Local`] -> [`FileTime::Calendar`] in the process's
///   local timezone, via `chrono::Local` (mirrors
///   `universaltime_to_localtime(posixtime_to_universaltime(_))`; DST-correct).
///
/// If the conversion falls outside `FileTime::Calendar`'s bounds (unreachable
/// in practice after [`clamp_to_otp_filetime`]), this degrades to
/// [`FileTime::Posix`] rather than panicking.
fn posix_to_file_time(seconds: i64, fmt: FileTimeFormat) -> FileTime {
    match fmt {
        FileTimeFormat::Posix => FileTime::Posix { seconds },
        FileTimeFormat::Universal => {
            broken_down_time(seconds, TimeZone::Utc).unwrap_or(FileTime::Posix { seconds })
        }
        FileTimeFormat::Local => {
            broken_down_time(seconds, TimeZone::Local).unwrap_or(FileTime::Posix { seconds })
        }
    }
}

/// Target timezone for calendar tuple conversion.
enum TimeZone {
    /// UTC.
    Utc,
    /// Process local timezone (DST-correct).
    Local,
}

fn calendar_from_parts(
    date: impl chrono::Datelike,
    time: impl chrono::Timelike,
) -> Option<FileTime> {
    Some(FileTime::Calendar {
        year: u16::try_from(date.year()).ok()?,
        month: u8::try_from(date.month()).ok()?,
        day: u8::try_from(date.day()).ok()?,
        hour: u8::try_from(time.hour()).ok()?,
        minute: u8::try_from(time.minute()).ok()?,
        second: u8::try_from(time.second()).ok()?,
    })
}

/// Convert POSIX seconds to a [`FileTime::Calendar`] in UTC or local time
/// using `chrono` without any `unsafe` libc FFI.
fn broken_down_time(seconds: i64, zone: TimeZone) -> Option<FileTime> {
    use chrono::{Local, TimeZone as _, Utc};

    let utc = Utc.timestamp_opt(seconds, 0).single()?;
    match zone {
        TimeZone::Utc => calendar_from_parts(utc, utc),
        TimeZone::Local => {
            let local = Local.from_utc_datetime(&utc.naive_utc());
            calendar_from_parts(local, local)
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_to_otp_filetime_upper_bound() {
        assert_eq!(clamp_to_otp_filetime(i64::MAX), EFILE_MAX_FILETIME);
        assert_eq!(
            clamp_to_otp_filetime(EFILE_MAX_FILETIME + 1),
            EFILE_MAX_FILETIME
        );
    }

    #[test]
    fn clamp_to_otp_filetime_lower_bound() {
        assert_eq!(clamp_to_otp_filetime(i64::MIN), EFILE_MIN_FILETIME);
        assert_eq!(
            clamp_to_otp_filetime(EFILE_MIN_FILETIME - 1),
            EFILE_MIN_FILETIME
        );
    }

    #[test]
    fn posix_to_file_time_posix_is_raw_seconds() {
        assert_eq!(
            posix_to_file_time(1_700_000_000, FileTimeFormat::Posix),
            FileTime::Posix {
                seconds: 1_700_000_000
            }
        );
    }

    #[test]
    fn posix_to_file_time_universal_pins_known_utc_tuple() {
        // 1_700_000_000 == 2023-11-14T22:13:20Z (verified independently;
        // `date -u -d @1700000000` -> Tue Nov 14 22:13:20 UTC 2023).
        // Universal conversion is timezone-independent, so this assertion is
        // deterministic regardless of the test host's TZ.
        assert_eq!(
            posix_to_file_time(1_700_000_000, FileTimeFormat::Universal),
            FileTime::Calendar {
                year: 2023,
                month: 11,
                day: 14,
                hour: 22,
                minute: 13,
                second: 20,
            }
        );
    }

    #[test]
    fn posix_to_file_time_universal_pins_epoch() {
        // The POSIX epoch in UTC -> {{1970,1,1},{0,0,0}}.
        assert_eq!(
            posix_to_file_time(0, FileTimeFormat::Universal),
            FileTime::Calendar {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
            }
        );
    }

    #[test]
    fn posix_to_file_time_local_yields_calendar_tuple() {
        // The exact local tuple depends on the host TZ, so we assert the
        // SHAPE (a calendar tuple, not a posix integer) rather than a fixed
        // value. The universal test above pins the conversion correctness.
        assert!(matches!(
            posix_to_file_time(1_700_000_000, FileTimeFormat::Local),
            FileTime::Calendar { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn otp_u32_field_narrows_like_otp_uint32() {
        assert_eq!(otp_u32_field(u64::from(u32::MAX)), u32::MAX);
        assert_eq!(otp_u32_field(u64::from(u32::MAX) + 1), 0);
        assert_eq!(otp_u32_field((1u64 << 32) | 42), 42);
    }

    #[cfg(unix)]
    #[test]
    fn read_handle_info_reports_four_access_outcomes_from_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        for (mode, expected) in [
            (0o000, Access::None),
            (0o200, Access::Write),
            (0o400, Access::Read),
            (0o600, Access::ReadWrite),
        ] {
            let path = dir.path().join(format!("mode_{mode:o}"));
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&path)
                .expect("open");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
            let info = read_handle_info(&file, FileTimeFormat::Posix).expect("handle info");
            assert_eq!(
                info.access.as_ref(),
                Some(&expected),
                "mode 0o{mode:o} must map to {expected:?}"
            );
            // Restore owner permissions so tempdir cleanup succeeds.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_file_info_populates_minor_device_from_rdev() {
        use std::os::unix::fs::MetadataExt;

        let null_path = Path::new("/dev/null");
        if let Ok(meta) = std::fs::metadata(null_path) {
            let info = read_file_info(null_path, FileTimeFormat::Posix).expect("/dev/null info");
            assert_eq!(info.minor_device, Some(u64::from(meta.rdev() as u32)));
            assert_ne!(info.minor_device, Some(0));
            assert_eq!(info.major_device, Some(u64::from(meta.dev() as u32)));
            assert_eq!(info.inode, Some(u64::from(meta.ino() as u32)));
        }
    }

    #[test]
    fn system_time_to_posix_floors_pre_epoch_fractions() {
        use std::time::{Duration, UNIX_EPOCH};

        // -0.5s before epoch -> st_mtime = -1 (tv_nsec = 500_000_000), not 0.
        assert_eq!(
            system_time_to_posix(Some(UNIX_EPOCH - Duration::from_millis(500))),
            Some(-1)
        );
        // Exact -1.0s before epoch -> -1.
        assert_eq!(
            system_time_to_posix(Some(UNIX_EPOCH - Duration::from_secs(1))),
            Some(-1)
        );
        // -1.2s before epoch -> -2.
        assert_eq!(
            system_time_to_posix(Some(UNIX_EPOCH - Duration::from_millis(1200))),
            Some(-2)
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_file_info_preserves_pre_epoch_fractional_unix_seconds() {
        use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("negfrac");
        std::fs::write(&path, b"x").expect("write");
        let ts = Timestamps {
            last_access: Timespec {
                tv_sec: -1,
                tv_nsec: 500_000_000,
            },
            last_modification: Timespec {
                tv_sec: -1,
                tv_nsec: 500_000_000,
            },
        };
        if utimensat(CWD, &path, &ts, AtFlags::empty()).is_ok() {
            let info = read_file_info(&path, FileTimeFormat::Posix).expect("info");
            assert_eq!(info.atime, Some(FileTime::Posix { seconds: -1 }));
            assert_eq!(info.mtime, Some(FileTime::Posix { seconds: -1 }));
        }
    }

    #[test]
    fn missing_timestamp_honors_requested_calendar_format() {
        assert_eq!(
            optional_time_to_file_time(None, FileTimeFormat::Universal),
            FileTime::Calendar {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
            }
        );
        assert!(matches!(
            optional_time_to_file_time(None, FileTimeFormat::Local),
            FileTime::Calendar { .. }
        ));
        assert_eq!(
            optional_time_to_file_time(None, FileTimeFormat::Posix),
            FileTime::Posix { seconds: 0 }
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_handle_info_survives_unlink_of_open_file() {
        use std::io::Write;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("open-then-unlinked");
        let mut file = std::fs::File::create(&path).expect("create");
        let data = b"still reachable by handle";
        file.write_all(data).expect("write");

        std::fs::remove_file(&path).expect("unlink while handle is live");
        let info =
            read_handle_info(&file, FileTimeFormat::Posix).expect("metadata from live handle");

        assert_eq!(info.size, Some(data.len() as u64));
        assert_eq!(info.file_type, Some(FileType::Regular));
        assert_eq!(
            info.links,
            Some(0),
            "an unlinked Unix file has no remaining directory entries"
        );
    }

    /// `fs_ops::list_dir` is the shared raw lister: it returns *every* entry's
    /// name as raw bytes, including names that are not valid UTF-8. The skip
    /// (`list_dir`) vs keep-as-binary (`list_dir_all`) decision is the encoding
    /// layer's job, not this function's. This pins that contract -- the
    /// per-request `+fnu` behaviour is end-to-end-tested in
    /// `tests/host_tests.rs`.
    /// A listing stops one name past its limit instead of reading the directory to the
    /// end; the caller refuses a result longer than the limit it asked for.
    #[test]
    fn list_dir_stops_one_entry_past_its_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        for n in 0..5 {
            std::fs::write(dir.path().join(format!("f{n}")), b"x").expect("write");
        }
        assert_eq!(list_dir(dir.path(), 5).expect("at the limit").len(), 5);
        assert_eq!(list_dir(dir.path(), 2).expect("past the limit").len(), 3);
        assert_eq!(list_dir(dir.path(), 0).expect("empty limit").len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn list_dir_returns_raw_bytes_for_decodable_and_undecodable_names() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("valid.txt"), b"x").expect("write valid");
        // An undecodable name: raw bytes 0xFF 0xFE are not valid UTF-8.
        let bad = OsStr::from_bytes(&[0xFF, 0xFE]);
        std::fs::File::create(dir.path().join(bad)).expect("create undecodable");

        let mut names = list_dir(dir.path(), usize::MAX).expect("list_dir");
        names.sort();

        // Both entries are present and carried as their exact raw bytes -- no
        // filtering at this layer.
        // Byte-sorted: "valid.txt" (0x76...) precedes the 0xFF-prefixed name.
        assert_eq!(
            names,
            vec![b"valid.txt".to_vec(), vec![0xFFu8, 0xFE]],
            "list_dir must return every entry's raw bytes, undecodable included"
        );
    }

    #[test]
    fn clamp_to_otp_filetime_in_range_unchanged() {
        // A normal "now-ish" timestamp passes through.
        assert_eq!(clamp_to_otp_filetime(1_700_000_000), 1_700_000_000);
        // The epoch itself passes through.
        assert_eq!(clamp_to_otp_filetime(0), 0);
        // The bounds themselves are in range.
        assert_eq!(
            clamp_to_otp_filetime(EFILE_MIN_FILETIME),
            EFILE_MIN_FILETIME
        );
        assert_eq!(
            clamp_to_otp_filetime(EFILE_MAX_FILETIME),
            EFILE_MAX_FILETIME
        );
    }

    #[test]
    fn del_dir_on_nonempty_is_eexist_not_enotempty() {
        // OTP `efile_del_dir` maps ENOTEMPTY -> EEXIST: `file:del_dir/1` over a
        // non-empty directory returns `{error, eexist}`, never `enotempty`.
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("nonempty");
        std::fs::create_dir(&dir).expect("mkdir");
        std::fs::write(dir.join("child"), b"x").expect("seed child");

        assert_eq!(del_dir(&dir), Err(PosixError::Eexist));
    }

    #[test]
    fn del_dir_on_empty_succeeds() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("empty");
        std::fs::create_dir(&dir).expect("mkdir");
        assert_eq!(del_dir(&dir), Ok(()));
        assert!(!dir.exists());
    }

    #[test]
    fn del_dir_on_missing_is_enoent() {
        // The ENOTEMPTY remap must not disturb other errnos.
        let root = tempfile::tempdir().expect("tempdir");
        let missing = root.path().join("does_not_exist");
        assert_eq!(del_dir(&missing), Err(PosixError::Enoent));
    }

    #[test]
    fn rename_onto_nonempty_dir_is_eexist_not_enotempty() {
        // OTP `efile_rename` maps ENOTEMPTY -> EEXIST: renaming a directory onto
        // a non-empty target returns `{error, eexist}`, never `enotempty`.
        let root = tempfile::tempdir().expect("tempdir");
        let src = root.path().join("src");
        let dst = root.path().join("dst");
        std::fs::create_dir(&src).expect("mkdir src");
        std::fs::write(src.join("a"), b"1").expect("seed src");
        std::fs::create_dir(&dst).expect("mkdir dst");
        std::fs::write(dst.join("b"), b"2").expect("seed dst");

        assert_eq!(rename(&src, &dst), Err(PosixError::Eexist));
    }

    #[test]
    fn delete_on_directory_is_eperm_not_eisdir() {
        // OTP `efile_del_file` maps EISDIR -> EPERM: `file:delete/1` on a
        // directory returns `{error, eperm}`, never `eisdir`. Linux `unlink`
        // sets EISDIR; C BEAM downgrades it.
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("a_directory");
        std::fs::create_dir(&dir).expect("mkdir");
        assert_eq!(delete(&dir), Err(PosixError::Eperm));
    }

    #[test]
    fn delete_succeeds_for_regular_file() {
        // The EISDIR remap must not disturb the success path.
        let root = tempfile::tempdir().expect("tempdir");
        let f = root.path().join("victim.txt");
        std::fs::write(&f, b"x").expect("seed");
        assert_eq!(delete(&f), Ok(()));
        assert!(!f.exists());
    }

    #[test]
    fn delete_missing_is_enoent() {
        let root = tempfile::tempdir().expect("tempdir");
        let missing = root.path().join("nope");
        assert_eq!(delete(&missing), Err(PosixError::Enoent));
    }

    #[test]
    fn rename_succeeds_for_simple_move() {
        // The ENOTEMPTY remap must not disturb the success path.
        let root = tempfile::tempdir().expect("tempdir");
        let src = root.path().join("from.txt");
        let dst = root.path().join("to.txt");
        std::fs::write(&src, b"x").expect("seed");
        assert_eq!(rename(&src, &dst), Ok(()));
        assert!(dst.exists() && !src.exists());
    }
}
