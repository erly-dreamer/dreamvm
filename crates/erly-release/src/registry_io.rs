//! The `RELEASES` registry file: thin `std::fs` edge.
//!
//! This is the filesystem half of the `RELEASES` registry support. The
//! sans-io core ([`crate::registry`]) turns bytes into typed
//! [`ReleaseEntry`](crate::ReleaseEntry) values and back; this module reads and
//! writes the file at a path.
//!
//! The edge is deliberately thin -- it does `std::fs::read` / `write` /
//! `rename` / `remove_file` and defers all parsing and encoding to the core,
//! mirroring how `erly-disk-log` keeps decode logic sans-io and lets the
//! consumer own the byte source.
//!
//! ## Atomic write
//!
//! OTP's `release_handler` has two write paths. The single-node path
//! ([`write_releases`]) is `do_write_release/3`: open, format, close --
//! a plain truncating overwrite. The master-node path
//! ([`write_releases_atomic`]) is `write_releases_m/3`
//! (`release_handler.erl:2618`), which performs a backup-and-rename dance so a
//! crash mid-write never leaves a truncated `RELEASES`:
//!
//! ```text
//!   1. Save "RELEASES.backup".
//!   2. Save "RELEASES.change" (copy of current RELEASES).
//!   3. Write the new content into "RELEASES.change".
//!   4. Rename "RELEASES.change" -> "RELEASES".
//!   5. Remove "RELEASES.backup".
//! ```
//!
//! OTP runs steps 1-5 across every master node via RPC; on this host the
//! cross-node fan-out is `release_handler`'s job (it rides the DREAM substrate
//! / `erly-rpc`). The reusable host-side primitive is the *local* atomic
//! sequence for one node, which is what [`write_releases_atomic`] implements:
//! the rename in step 4 is the atomic commit on POSIX, and the backup in step 1
//! is the rollback source if any step before the rename fails.

use std::path::Path;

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
    let bytes = std::fs::read(path).map_err(|source| ReleaseError::Io { source })?;
    parse_releases(&bytes)
}

/// Write `entries` to a `RELEASES` file at `path` (non-atomic overwrite).
///
/// Mirrors the single-node `do_write_release/3` path: truncate and write. Use
/// [`write_releases_atomic`] when a crash mid-write must not be able to leave a
/// truncated registry.
///
/// # Errors
///
/// [`ReleaseError::Io`] if the file cannot be written.
pub fn write_releases(path: &Path, entries: &[ReleaseEntry]) -> Result<(), ReleaseError> {
    let content = print_releases(entries);
    std::fs::write(path, content.as_bytes()).map_err(|source| ReleaseError::Io { source })
}

/// Ensure a `RELEASES` file exists at `path`, creating an empty one if not.
///
/// Mirrors `do_ensure_RELEASES/1` (`release_handler.erl:2755`), which writes
/// the literal `"[]. "` for a missing file. An empty registry parses back to an
/// empty entry list.
///
/// Returns `true` if a new empty file was created, `false` if one already
/// existed.
///
/// # Errors
///
/// [`ReleaseError::Io`] for any I/O error other than the file being absent.
pub fn ensure_releases(path: &Path) -> Result<bool, ReleaseError> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Byte-identical to do_ensure_RELEASES/1's `do_write_file(RelFile, "[]. ")`.
            std::fs::write(path, b"[]. ").map_err(|source| ReleaseError::Io { source })?;
            Ok(true)
        }
        Err(source) => Err(ReleaseError::Io { source }),
    }
}

/// Atomically write `entries` to the `RELEASES` file in `dir`.
///
/// Reproduces the local steps of `release_handler:write_releases_m/3`
/// (`release_handler.erl:2618`) for a single node:
///
/// 1. If `RELEASES` exists, copy it to `RELEASES.backup` and `RELEASES.change`.
/// 2. Write the new content to `RELEASES.change`.
/// 3. Rename `RELEASES.change` -> `RELEASES` (the atomic commit on POSIX).
/// 4. Remove `RELEASES.backup` (best effort -- failure here is non-fatal, as in
///    OTP, since the commit has already happened).
///
/// If any step *before* the rename fails, the original `RELEASES` is left
/// untouched (we never truncate it in place) and the temporary files are
/// cleaned up best-effort. If the rename itself fails, we attempt to restore
/// from the backup, matching OTP's `takewhile(... root_dir_relative_rename_file,
/// [Backup, RelFile])` recovery.
///
/// `dir` is the directory holding `RELEASES` (`$ROOT/releases`).
///
/// # Errors
///
/// [`ReleaseError::Io`] if the new content cannot be staged or committed.
pub fn write_releases_atomic(dir: &Path, entries: &[ReleaseEntry]) -> Result<(), ReleaseError> {
    let rel_file = dir.join("RELEASES");
    let backup = dir.join("RELEASES.backup");
    let change = dir.join("RELEASES.change");

    let had_existing = rel_file.exists();

    // Step 1: back up the current RELEASES (if any) to both .backup and .change.
    // OTP copies to both so .change starts as the current content before the
    // new content is written over it; .backup is the rollback source.
    if had_existing {
        copy_file(&rel_file, &backup)?;
        copy_file(&rel_file, &change)?;
    }

    // Step 2: write the new content into .change.
    let content = print_releases(entries);
    if let Err(source) = std::fs::write(&change, content.as_bytes()) {
        // Staging failed; the original RELEASES is untouched. Clean up.
        cleanup(&[&backup, &change]);
        return Err(ReleaseError::Io { source });
    }

    // Step 3: atomic commit.
    if let Err(source) = std::fs::rename(&change, &rel_file) {
        // Commit failed. Try to restore the original from the backup, then
        // surface the error. (If there was no existing file, there is nothing
        // to restore -- the rename failure is the only signal.)
        if had_existing {
            let _ = std::fs::rename(&backup, &rel_file);
        }
        cleanup(&[&backup, &change]);
        return Err(ReleaseError::Io { source });
    }

    // Step 4: remove the backup. Best effort -- the commit already happened.
    cleanup(&[&backup, &change]);
    Ok(())
}

fn copy_file(from: &Path, to: &Path) -> Result<(), ReleaseError> {
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|source| ReleaseError::Io { source })
}

/// Best-effort removal of temporary files. Errors are intentionally ignored:
/// these run on cleanup / recovery paths where a leftover temp file is a
/// cosmetic wart, not a correctness fault (OTP's `remove_files(... allowed to
/// fail)` has the same stance for the backup-removal step).
fn cleanup(paths: &[&Path]) {
    for p in paths {
        let _ = std::fs::remove_file(p);
    }
}
