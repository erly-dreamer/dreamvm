//! `std::fs` handlers for file operations.
//!
//! Each function operates on a [`std::path::Path`] and returns a typed result or
//! a [`PosixError`]. Filesystem errors are mapped via
//! [`crate::posix::io_error_to_posix`].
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

use erly_inspect::file::{Access, FileInfo, FileTime, FileTimeFormat, FileType, PosixError};

use crate::posix::io_error_to_posix;

// ---------------------------------------------------------------------------
// Read surface
// ---------------------------------------------------------------------------

/// Read the full contents of `path`.
///
/// Reference: `prim_file:read_file/1` -> `prim_file_nif.c:efile_readfile`.
pub fn read_file(path: &Path) -> Result<Vec<u8>, PosixError> {
    std::fs::read(path).map_err(|e| io_error_to_posix(&e))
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
    metadata_to_file_info(&meta, time_format)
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
    metadata_to_file_info(&meta, time_format)
}

/// Lstat `path` (does not follow symlinks), rendering times per `time_format`.
///
/// See [`read_file_info`] for the `time_format` semantics.
///
/// Reference: `prim_file:read_link_info/1` -> `prim_file_nif.c:efile_fileinfo`
/// using `efile_getpathinfo` with lstat flag.
pub fn read_link_info(path: &Path, time_format: FileTimeFormat) -> Result<FileInfo, PosixError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| io_error_to_posix(&e))?;
    metadata_to_file_info(&meta, time_format)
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
pub fn list_dir(path: &Path) -> Result<Vec<Vec<u8>>, PosixError> {
    let rd = std::fs::read_dir(path).map_err(|e| io_error_to_posix(&e))?;
    let mut names = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| io_error_to_posix(&e))?;
        names.push(os_str_to_bytes(&entry.file_name()));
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

/// `true` if `path` resolves to the current working directory, by comparing the
/// `(device, inode)` identity of `path` and `.` -- the test OTP's
/// `efile_del_dir` performs before downgrading `EEXIST` to `EINVAL`.
fn is_cwd(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(path), std::fs::metadata(".")) {
        (Ok(p), Ok(cwd)) => p.dev() == cwd.dev() && p.ino() == cwd.ino(),
        _ => false,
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
/// OTP performs the calendar conversion in `prim_file:adjust_times/2` (the
/// `from_posix_seconds` helpers call `erlang:posixtime_to_universaltime` and
/// `universaltime_to_localtime`). Because erly impersonates the whole
/// `file_server` round-trip (the calendar conversion never reaches a real OTP
/// client), the conversion happens here, mirroring OTP's mechanism via the OS
/// `gmtime_r` / `localtime_r` -- DST-correct and timezone-aware.
///
/// Access is approximated from `permissions().readonly()` as a v0.1
/// simplification of OTP's mode-based access derivation (`prim_file_nif.c`
/// derives access from `st_mode` bits). A `readonly` flag means `Access::Read`;
/// otherwise `Access::ReadWrite`. The write-only case (`Access::Write`) and
/// `Access::None` are not observable via `permissions().readonly()` on Rust's
/// stable API.
fn metadata_to_file_info(
    meta: &std::fs::Metadata,
    time_format: FileTimeFormat,
) -> Result<FileInfo, PosixError> {
    let size = meta.len();
    let file_type = classify_file_type(meta);
    let access = if meta.permissions().readonly() {
        Access::Read
    } else {
        Access::ReadWrite
    };
    let mtime = system_time_to_posix(meta.modified().ok())
        .map(|s| posix_to_file_time(clamp_to_otp_filetime(s), time_format))
        .unwrap_or(FileTime::Posix { seconds: 0 });
    let atime = system_time_to_posix(meta.accessed().ok())
        .map(|s| posix_to_file_time(clamp_to_otp_filetime(s), time_format))
        .unwrap_or(FileTime::Posix { seconds: 0 });

    // ctime (last status-change): Unix-specific via MetadataExt::ctime().
    // Windows "creation time" is not modelled here.
    #[cfg(unix)]
    let ctime = {
        use std::os::unix::fs::MetadataExt;
        posix_to_file_time(clamp_to_otp_filetime(meta.ctime()), time_format)
    };
    #[cfg(not(unix))]
    let ctime = FileTime::Posix { seconds: 0 };

    // Unix-specific fields.
    #[cfg(unix)]
    let (mode, links, major_device, minor_device, inode, uid, gid) = {
        use std::os::unix::fs::MetadataExt;
        let links = links_from_nlink(meta.nlink())?;
        (
            meta.mode(),
            links,
            // major_device = st_dev (the device the file resides on).
            // minor_device is left 0: it is only meaningful for character/block
            // device files (file.hrl: "Only valid for character devices on
            // Unix"), which the boot path never touches. A faithful split for
            // device nodes would use st_rdev (`meta.rdev()`) -- deferred until a
            // caller serves them; verify the exact prim_file mapping against
            // OTP source before relying on it.
            meta.dev(),
            0u64,
            meta.ino(),
            meta.uid(),
            meta.gid(),
        )
    };
    #[cfg(not(unix))]
    let (mode, links, major_device, minor_device, inode, uid, gid) =
        (0u32, 1u32, 0u64, 0u64, 0u64, 0u32, 0u32);

    Ok(FileInfo {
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
    })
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

#[cfg(unix)]
fn links_from_nlink(nlink: u64) -> Result<u32, PosixError> {
    u32::try_from(nlink).map_err(|_| PosixError::Eoverflow)
}

/// Convert a `SystemTime` to POSIX seconds (i64).
///
/// Returns `None` only when `t` is `None` (i.e. the `SystemTime` field was
/// unavailable). Returns `Some(negative)` for pre-epoch times (the
/// `SystemTimeError::duration()` gives the duration before the epoch, which
/// is negated). Never returns `None` solely because the time is pre-epoch.
fn system_time_to_posix(t: Option<std::time::SystemTime>) -> Option<i64> {
    let t = t?;
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => Some(d.as_secs() as i64),
        Err(e) => {
            // Pre-epoch: duration before UNIX_EPOCH.
            Some(-(e.duration().as_secs() as i64))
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
///   `gmtime_r` (mirrors `erlang:posixtime_to_universaltime/1`).
/// - [`FileTimeFormat::Local`] -> [`FileTime::Calendar`] in the process's
///   local timezone, via `localtime_r` (mirrors
///   `universaltime_to_localtime(posixtime_to_universaltime(_))`; DST-correct
///   because the OS owns the zoneinfo lookup).
///
/// If the OS conversion fails (returns NULL -- only possible for an
/// out-of-range value, which the prior [`clamp_to_otp_filetime`] makes
/// unreachable in practice), this degrades to [`FileTime::Posix`] rather than
/// panicking. The clamp keeps every input within the year range `gmtime_r` /
/// `localtime_r` accept, so the fallback is a belt-and-suspenders guard, not a
/// load-bearing path.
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

/// Which OS broken-down-time function to call.
enum TimeZone {
    /// `gmtime_r` -- UTC.
    Utc,
    /// `localtime_r` -- process local timezone (DST-correct).
    Local,
}

/// Convert POSIX seconds to a [`FileTime::Calendar`] via the OS's `gmtime_r`
/// (UTC) or `localtime_r` (local zone).
///
/// Returns `None` if the libc call returns NULL (out-of-range input; the
/// caller's clamp makes this unreachable in practice).
///
/// # Safety
///
/// This is the crate's only `unsafe` FFI. The contract:
/// - `gmtime_r` / `localtime_r` take a `*const time_t` (read) and a
///   `*mut tm` (written), both of which point at stack locals that outlive
///   the call; no aliasing.
/// - The reentrant `_r` variants write into the caller-supplied `tm` and do
///   not touch shared static state (unlike `gmtime` / `localtime`), so they
///   are thread-safe.
/// - `localtime_r` reads the `TZ` environment / zoneinfo. It is sound provided
///   the process does not concurrently mutate `TZ`; under edition 2024
///   `std::env::set_var` is itself `unsafe`, so that obligation sits with any
///   would-be `setenv("TZ")` caller. erly / DREAM do not mutate `TZ` at
///   runtime.
#[allow(unsafe_code)] // single audited libc FFI; see crate-root lint note.
fn broken_down_time(seconds: i64, zone: TimeZone) -> Option<FileTime> {
    // SAFETY: see the function-level # Safety note. `t` and `tm` are stack
    // locals; the `_r` variants are reentrant and write only into `tm`.
    let tm = unsafe {
        let t: libc::time_t = seconds as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        let ret = match zone {
            TimeZone::Utc => libc::gmtime_r(&t, &mut tm),
            TimeZone::Local => libc::localtime_r(&t, &mut tm),
        };
        if ret.is_null() {
            return None;
        }
        tm
    };
    Some(FileTime::Calendar {
        // struct tm year is years since 1900; month is 0-11.
        year: u16::try_from(tm.tm_year + 1900).ok()?,
        month: u8::try_from(tm.tm_mon + 1).ok()?,
        day: u8::try_from(tm.tm_mday).ok()?,
        hour: u8::try_from(tm.tm_hour).ok()?,
        minute: u8::try_from(tm.tm_min).ok()?,
        second: u8::try_from(tm.tm_sec).ok()?,
    })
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
    fn links_from_nlink_rejects_u32_overflow() {
        assert_eq!(links_from_nlink(u64::from(u32::MAX)).unwrap(), u32::MAX);
        assert_eq!(
            links_from_nlink(u64::from(u32::MAX) + 1).unwrap_err(),
            PosixError::Eoverflow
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

        let mut names = list_dir(dir.path()).expect("list_dir");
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
