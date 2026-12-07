//! `std::io::Error` -> [`PosixError`] mapping.
//!
//! Maps native OS error codes through the shared target-qualified
//! [`crate::errno::errno_name`] table (matching OTP's `erl_errno_id`), then
//! falls back to Rust `ErrorKind` for synthetic `io::Error` values without a
//! native errno. Reference: `erts/emulator/beam/erl_errno_str.c` and
//! `lib/kernel/src/file.erl:315-333`.

use std::io;

use erly_inspect::file::PosixError;

/// Convert a `std::io::Error` to its [`PosixError`] representation.
///
/// On Unix, native OS error codes are mapped first through the target-qualified
/// [`crate::errno::errno_name`] table so distinct errnos that share a Rust
/// `ErrorKind` (such as `EPERM` vs `EACCES`, or `ETIMEDOUT` vs synthetic
/// timeouts) keep their exact OTP atom names, and unnamed native codes surface
/// as `errno_<N>` rather than collapsing into `eio`.
///
/// Synthetic `io::Error` values without a raw OS error code (and non-Unix host
/// errors) map via `ErrorKind`, with `PosixError::Eio` as the generic fallback.
pub fn io_error_to_posix(e: &io::Error) -> PosixError {
    // Primary (Unix): preserve native OS errno identity verbatim before any
    // lossy `ErrorKind` bucket (e.g. `EPERM` vs `EACCES`, `ETIMEDOUT`,
    // `EDQUOT`, or unnamed `errno_<N>`).
    #[cfg(unix)]
    if let Some(code) = e.raw_os_error() {
        return raw_errno_to_posix(code);
    }

    // Secondary: synthetic `io::Error` (no raw OS code) or non-Unix host error.
    match e.kind() {
        io::ErrorKind::NotFound => PosixError::Enoent,
        io::ErrorKind::PermissionDenied => PosixError::Eacces,
        io::ErrorKind::AlreadyExists => PosixError::Eexist,
        io::ErrorKind::WouldBlock => PosixError::Eagain,
        io::ErrorKind::InvalidInput => PosixError::Einval,
        io::ErrorKind::TimedOut => PosixError::Other("etimedout".to_owned()),
        io::ErrorKind::WriteZero | io::ErrorKind::StorageFull => PosixError::Enospc,
        io::ErrorKind::Interrupted => PosixError::Eintr,
        io::ErrorKind::BrokenPipe => PosixError::Epipe,
        io::ErrorKind::OutOfMemory => PosixError::Enomem,
        io::ErrorKind::IsADirectory => PosixError::Eisdir,
        io::ErrorKind::NotADirectory => PosixError::Enotdir,
        io::ErrorKind::DirectoryNotEmpty => PosixError::Other("enotempty".to_owned()),
        io::ErrorKind::ReadOnlyFilesystem => PosixError::Erofs,
        io::ErrorKind::FileTooLarge => PosixError::Efbig,
        io::ErrorKind::CrossesDevices => PosixError::Exdev,
        io::ErrorKind::TooManyLinks => PosixError::Emlink,
        io::ErrorKind::InvalidFilename => PosixError::Enametoolong,
        io::ErrorKind::Unsupported => PosixError::Enotsup,
        io::ErrorKind::QuotaExceeded => PosixError::Edquot,
        io::ErrorKind::ResourceBusy => PosixError::Ebusy,
        io::ErrorKind::Deadlock => PosixError::Edeadlk,
        io::ErrorKind::ExecutableFileBusy => PosixError::Etxtbsy,
        io::ErrorKind::StaleNetworkFileHandle => PosixError::Estale,
        _ => PosixError::Eio,
    }
}

/// Convert a raw Unix `errno` integer into a [`PosixError`] via the shared
/// target-qualified table, preserving unnamed codes as `errno_<N>`.
#[cfg(unix)]
pub(crate) fn raw_errno_to_posix(code: i32) -> PosixError {
    match crate::errno::errno_name(code) {
        Some(name) => PosixError::from_atom_str(name),
        None => PosixError::Other(format!("errno_{code}")),
    }
}

/// Convert a `rustix::io::Errno` into a [`PosixError`] via the shared
/// target-qualified table.
#[cfg(unix)]
pub(crate) fn rustix_errno_to_posix(err: rustix::io::Errno) -> PosixError {
    raw_errno_to_posix(err.raw_os_error())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_err(kind: io::ErrorKind) -> io::Error {
        io::Error::new(kind, "test")
    }

    #[test]
    fn not_found_maps_to_enoent() {
        assert_eq!(
            io_error_to_posix(&kind_err(io::ErrorKind::NotFound)),
            PosixError::Enoent
        );
    }

    #[test]
    fn synthetic_permission_denied_maps_to_eacces() {
        assert_eq!(
            io_error_to_posix(&kind_err(io::ErrorKind::PermissionDenied)),
            PosixError::Eacces
        );
    }

    #[cfg(unix)]
    #[test]
    fn native_eperm_and_eacces_stay_distinct() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(libc::EPERM)),
            PosixError::Eperm
        );
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(libc::EACCES)),
            PosixError::Eacces
        );
    }

    #[cfg(unix)]
    #[test]
    fn native_etimedout_and_edquot_keep_their_names() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(libc::ETIMEDOUT)),
            PosixError::Other("etimedout".to_owned())
        );
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(libc::EDQUOT)),
            PosixError::Edquot
        );
    }

    #[test]
    fn synthetic_timed_out_maps_to_etimedout() {
        assert_eq!(
            io_error_to_posix(&kind_err(io::ErrorKind::TimedOut)),
            PosixError::Other("etimedout".to_owned())
        );
    }

    /// A native `ENOSYS` is `Unsupported` to Rust, but OTP names it `enosys`; only
    /// a synthetic unsupported error, which has no errno, is `enotsup`.
    #[cfg(unix)]
    #[test]
    fn native_enosys_keeps_its_name_and_synthetic_unsupported_is_enotsup() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(libc::ENOSYS)),
            PosixError::Enosys
        );
        assert_eq!(
            io_error_to_posix(&kind_err(io::ErrorKind::Unsupported)),
            PosixError::Enotsup
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unnamed_native_errno_preserves_numeric_identity() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(41)),
            PosixError::Other("errno_41".to_owned())
        );
    }

    #[test]
    fn already_exists_maps_to_eexist() {
        assert_eq!(
            io_error_to_posix(&kind_err(io::ErrorKind::AlreadyExists)),
            PosixError::Eexist
        );
    }

    #[test]
    fn is_a_directory_maps_to_eisdir() {
        assert_eq!(
            io_error_to_posix(&kind_err(io::ErrorKind::IsADirectory)),
            PosixError::Eisdir
        );
    }

    #[test]
    fn not_a_directory_maps_to_enotdir() {
        assert_eq!(
            io_error_to_posix(&kind_err(io::ErrorKind::NotADirectory)),
            PosixError::Enotdir
        );
    }

    #[cfg(unix)]
    #[test]
    fn raw_enospc_maps_to_enospc() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(libc::ENOSPC)),
            PosixError::Enospc
        );
    }

    #[cfg(unix)]
    #[test]
    fn raw_eloop_maps_to_eloop() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(libc::ELOOP)),
            PosixError::Eloop
        );
    }

    #[cfg(unix)]
    #[test]
    fn raw_emfile_maps_to_emfile() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(libc::EMFILE)),
            PosixError::Emfile
        );
    }

    #[cfg(unix)]
    #[test]
    fn raw_erofs_maps_to_erofs() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(libc::EROFS)),
            PosixError::Erofs
        );
    }

    #[test]
    fn unknown_synthetic_error_maps_to_eio() {
        assert_eq!(
            io_error_to_posix(&io::Error::other("mystery")),
            PosixError::Eio
        );
    }

    #[test]
    fn directory_not_empty_maps_to_other_enotempty() {
        assert_eq!(
            io_error_to_posix(&kind_err(io::ErrorKind::DirectoryNotEmpty)),
            PosixError::Other("enotempty".to_owned())
        );
    }

    #[cfg(unix)]
    #[test]
    fn raw_enotempty_maps_to_other_enotempty() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(libc::ENOTEMPTY)),
            PosixError::Other("enotempty".to_owned())
        );
    }
}
