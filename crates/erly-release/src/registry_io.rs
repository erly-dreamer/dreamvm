//! Filesystem access for the `RELEASES` registry.
//!
//! Registry contents are parsed and rendered by [`crate::registry`].
//! [`write_releases_atomic`] replaces the registry from a private staging file
//! in the destination directory. [`ensure_releases`] publishes an empty
//! registry from a private staging file only when the destination is absent.

use std::io::{ErrorKind, Write as _};
use std::path::Path;

use tempfile::{Builder, NamedTempFile};

use crate::error::ReleaseError;
use crate::registry::{ReleaseEntry, parse_releases, print_releases};

/// Read and parse a `RELEASES` file at `path` into typed entries.
///
/// The host-side equivalent of `release_handler.erl`'s
/// `consult(File) -> file:consult(...)` followed by the `{ok, [Term]}` match.
///
/// # Errors
///
/// - [`ReleaseError::Io`] if the file cannot be read.
/// - [`ReleaseError::ReleasesSourceDecode`] / [`ReleaseError::ReleasesMalformed`]
///   from [`parse_releases`] if the contents are not a well-formed registry.
pub fn read_releases(path: &Path) -> Result<Vec<ReleaseEntry>, ReleaseError> {
    let bytes = std::fs::read(path).map_err(|source| ReleaseError::Io {
        op: "read",
        path: path.to_path_buf(),
        source,
    })?;
    parse_releases(&bytes)
}

/// Write `entries` to a `RELEASES` file at `path` (non-atomic overwrite).
///
/// Mirrors the single-node `do_write_release/3` path: truncate and write. Use
/// [`write_releases_atomic`] when a process interruption mid-write must not
/// leave a truncated registry. The atomic writer's staging rename makes no
/// `fsync`-backed power-loss durability guarantee; it orders names within a
/// running system.
///
/// # Errors
///
/// [`ReleaseError::Io`] if the file cannot be written.
pub fn write_releases(path: &Path, entries: &[ReleaseEntry]) -> Result<(), ReleaseError> {
    let content = print_releases(entries);
    std::fs::write(path, content.as_bytes()).map_err(|source| ReleaseError::Io {
        op: "write",
        path: path.to_path_buf(),
        source,
    })
}

/// Create an empty `RELEASES` registry if `path` is absent.
///
/// Publish OTP's empty registry contents, `"[]. "`, atomically. Returns `true`
/// when this call creates the file and `false` when a directory entry already
/// occupies `path`, including a symlink or a file created by a concurrent call.
///
/// # Errors
///
/// [`ReleaseError::Io`] if checking the path, staging the file, or publishing
/// it fails for a reason other than an existing destination.
pub fn ensure_releases(path: &Path) -> Result<bool, ReleaseError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(source) => {
            return Err(ReleaseError::Io {
                op: "probe",
                path: path.to_path_buf(),
                source,
            });
        }
    }
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    match stage(dir, b"[]. ")?.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(ReleaseError::Io {
            op: "publish",
            path: path.to_path_buf(),
            source: e.error,
        }),
    }
}

/// Atomically write `entries` to the `RELEASES` file in `dir`.
///
/// Each call writes a private file in `dir` and atomically replaces
/// `RELEASES` only after the complete contents have been staged. A failed
/// write or rename leaves the prior registry in place.
///
/// `dir` is the directory holding `RELEASES` (`$ROOT/releases`).
///
/// # Errors
///
/// [`ReleaseError::Io`] if the new content cannot be staged or committed.
pub fn write_releases_atomic(dir: &Path, entries: &[ReleaseEntry]) -> Result<(), ReleaseError> {
    let content = print_releases(entries);
    let destination = dir.join("RELEASES");
    stage(dir, content.as_bytes())?
        .persist(&destination)
        .map_err(|e| ReleaseError::Io {
            op: "commit",
            path: destination,
            source: e.error,
        })?;
    Ok(())
}

fn stage(dir: &Path, content: &[u8]) -> Result<NamedTempFile, ReleaseError> {
    let mut builder = Builder::new();
    builder.prefix(".releases-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
    }
    let mut file = builder
        .tempfile_in(dir)
        .map_err(|source| ReleaseError::Io {
            op: "stage",
            path: dir.to_path_buf(),
            source,
        })?;
    let staged_path = file.path().to_path_buf();
    file.write_all(content).map_err(|source| ReleaseError::Io {
        op: "stage",
        path: staged_path,
        source,
    })?;
    Ok(file)
}
