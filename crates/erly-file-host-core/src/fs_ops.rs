//! `std::fs` handlers for each `FileRequest` variant.
//!
//! Each function operates on an already-resolved (sandbox-relative)
//! [`std::path::Path`] and returns a typed result or a [`PosixError`].
//! Filesystem errors are mapped via [`crate::posix::io_error_to_posix`].
//!
//! Unix-specific metadata (`mode`, `nlink`, `dev`, `ino`, `uid`, `gid`,
//! `ctime`) is gated with `#[cfg(unix)]`; a `#[cfg(not(unix))]` fallback
//! returns zeros so the crate still compiles on non-Unix targets.
//! The primary supported target is Linux.
//!
//! ## No-sandbox escape hatch
//!
//! [`cwd_raw`] returns the raw process CWD without sandbox-rooting.
//! Sandboxed callers should use the `FileHost`/`FileRoot` path; `cwd_raw`
//! is the escape hatch for callers (e.g. DREAM's boot daemon) that have no
//! configured sandbox and need an unsandboxed CWD.

use std::path::{Path, PathBuf};

use erly_file::{Access, FileInfo, FileTime, FileType, PosixError};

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

/// Stat `path` (follows symlinks).
///
/// Reference: `prim_file:read_file_info/1` -> `prim_file_nif.c:efile_fileinfo`
/// using `efile_getpathinfo` (stat, not lstat).
pub fn read_file_info(path: &Path) -> Result<FileInfo, PosixError> {
    let meta = std::fs::metadata(path).map_err(|e| io_error_to_posix(&e))?;
    metadata_to_file_info(&meta, path)
}

/// Lstat `path` (does not follow symlinks).
///
/// Reference: `prim_file:read_link_info/1` -> `prim_file_nif.c:efile_fileinfo`
/// using `efile_getpathinfo` with lstat flag.
pub fn read_link_info(path: &Path) -> Result<FileInfo, PosixError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| io_error_to_posix(&e))?;
    metadata_to_file_info(&meta, path)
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
/// Returns the file names (not full paths) as raw byte sequences, one per
/// entry. The caller is responsible for deciding what to do with entries
/// whose bytes are not valid UTF-8 (skip for `list_dir`, include as binary
/// for `list_dir_all`).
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
/// This is the escape hatch for callers (e.g. DREAM's boot daemon) that have
/// no configured [`crate::config::FileRoot`] and therefore cannot go through
/// the normal `FileHost`/`FileRoot` path. Sandboxed callers should resolve
/// CWD via their `FileRoot`; this function intentionally bypasses that.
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

/// Write (create or overwrite) `path` with `data`.
///
/// Reference: `prim_file:write_file/2` -> `prim_file_nif.c:efile_writefile`.
pub fn write_file(path: &Path, data: &[u8]) -> Result<(), PosixError> {
    std::fs::write(path, data).map_err(|e| io_error_to_posix(&e))
}

/// Create directory at `path` (non-recursive, single component).
///
/// Reference: `prim_file:make_dir/1` -> `prim_file_nif.c:efile_mkdir`.
pub fn make_dir(path: &Path) -> Result<(), PosixError> {
    std::fs::create_dir(path).map_err(|e| io_error_to_posix(&e))
}

/// Remove an empty directory at `path`.
///
/// Reference: `prim_file:del_dir/1` -> `prim_file_nif.c:efile_rmdir`.
pub fn del_dir(path: &Path) -> Result<(), PosixError> {
    std::fs::remove_dir(path).map_err(|e| io_error_to_posix(&e))
}

/// Remove the file at `path`.
///
/// Reference: `prim_file:delete/1` -> `prim_file_nif.c:efile_delete`.
pub fn delete(path: &Path) -> Result<(), PosixError> {
    std::fs::remove_file(path).map_err(|e| io_error_to_posix(&e))
}

/// Rename / move `from` to `to`.
///
/// Reference: `prim_file:rename/2` -> `prim_file_nif.c:efile_rename`.
pub fn rename(from: &Path, to: &Path) -> Result<(), PosixError> {
    std::fs::rename(from, to).map_err(|e| io_error_to_posix(&e))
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

/// Convert `std::fs::Metadata` to a `FileInfo`.
///
/// Times are POSIX integer seconds (`prim_file_nif.c` uses
/// `enif_make_int64`). The calendar conversion is `file.erl`'s client-side
/// job and is not performed here.
///
/// Access is approximated from `permissions().readonly()` as a v0.1
/// simplification of OTP's mode-based access derivation (`prim_file_nif.c`
/// derives access from `st_mode` bits). A `readonly` flag means `Access::Read`;
/// otherwise `Access::ReadWrite`. The write-only case (`Access::Write`) and
/// `Access::None` are not observable via `permissions().readonly()` on Rust's
/// stable API.
fn metadata_to_file_info(meta: &std::fs::Metadata, _path: &Path) -> Result<FileInfo, PosixError> {
    let size = meta.len();
    let file_type = classify_file_type(meta);
    let access = if meta.permissions().readonly() {
        Access::Read
    } else {
        Access::ReadWrite
    };
    let mtime = system_time_to_posix(meta.modified().ok())
        .map(|s| FileTime::Posix {
            seconds: clamp_to_otp_filetime(s),
        })
        .unwrap_or(FileTime::Posix { seconds: 0 });
    let atime = system_time_to_posix(meta.accessed().ok())
        .map(|s| FileTime::Posix {
            seconds: clamp_to_otp_filetime(s),
        })
        .unwrap_or(FileTime::Posix { seconds: 0 });

    // ctime (last status-change): Unix-specific via MetadataExt::ctime().
    // Windows "creation time" is not modelled here.
    #[cfg(unix)]
    let ctime = {
        use std::os::unix::fs::MetadataExt;
        FileTime::Posix {
            seconds: clamp_to_otp_filetime(meta.ctime()),
        }
    };
    #[cfg(not(unix))]
    let ctime = FileTime::Posix { seconds: 0 };

    // Unix-specific fields.
    #[cfg(unix)]
    let (mode, links, major_device, minor_device, inode, uid, gid) = {
        use std::os::unix::fs::MetadataExt;
        (
            meta.mode(),
            meta.nlink() as u32,
            // major_device = st_dev (the device the file resides on).
            // minor_device is left 0: it is only meaningful for character/block
            // device files (file.hrl: "Only valid for character devices on
            // Unix"), which the boot path never touches. A faithful split for
            // device nodes would use st_rdev (`meta.rdev()`) -- deferred until a
            // consumer serves them; verify the exact prim_file mapping against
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
        size,
        file_type,
        access,
        atime,
        mtime,
        ctime,
        mode,
        links,
        major_device,
        minor_device,
        inode,
        uid,
        gid,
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
}
