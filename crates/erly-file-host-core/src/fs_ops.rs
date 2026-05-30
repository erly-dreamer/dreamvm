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

/// Read the target of a symbolic link at `path`.
///
/// Reference: `prim_file:read_link/1` -> `prim_file_nif.c:efile_readlink`.
pub fn read_link(path: &Path) -> Result<PathBuf, PosixError> {
    std::fs::read_link(path).map_err(|e| io_error_to_posix(&e))
}

/// List the entries in directory `path`.
///
/// Returns the file names (not full paths) as strings. The order is
/// filesystem-order (undefined, consistent with OTP's `prim_file:list_dir`).
///
/// Reference: `prim_file:list_dir/1` -> `prim_file_nif.c:efile_listdir`.
pub fn list_dir(path: &Path) -> Result<Vec<String>, PosixError> {
    let rd = std::fs::read_dir(path).map_err(|e| io_error_to_posix(&e))?;
    let mut names = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| io_error_to_posix(&e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        names.push(name);
    }
    Ok(names)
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
        .map(|s| FileTime::Posix { seconds: s })
        .unwrap_or(FileTime::Posix { seconds: 0 });
    let atime = system_time_to_posix(meta.accessed().ok())
        .map(|s| FileTime::Posix { seconds: s })
        .unwrap_or(FileTime::Posix { seconds: 0 });

    // ctime (last status-change): Unix-specific via MetadataExt::ctime().
    // Windows "creation time" is not modelled here.
    #[cfg(unix)]
    let ctime = {
        use std::os::unix::fs::MetadataExt;
        FileTime::Posix {
            seconds: meta.ctime(),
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
