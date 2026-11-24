//! `std::io::Error` -> [`PosixError`] mapping.
//!
//! Maps Rust `ErrorKind` and raw OS error codes onto the OTP posix atom set.
//! Reference: `kernel/src/file.erl:315-333` for the documented posix atom set.

use std::io;

use erly_inspect::file::PosixError;

/// Convert a `std::io::Error` to the closest `PosixError`.
///
/// Matches `ErrorKind` for the well-known stable set, then falls through to
/// raw OS error codes for the Linux-specific variants Rust does not yet (or
/// does not stably) expose as `ErrorKind`. The final fallback is `Eio`.
///
/// This is not a security gate; it is a protocol-fidelity mapping so the host
/// returns the same posix atoms a real OTP `prim_file` port would.
///
/// ENOTEMPTY (errno 39): `file.erl`'s `posix()` type (file.erl:315-333) does
/// NOT include `enotempty`, so `erly-file` models it as
/// `PosixError::Other("enotempty")`. Producing `PosixError::Other("enotempty")`
/// on the host side round-trips faithfully through `PosixError::from_atom_str`.
/// Using `Eacces` ("permission denied") would mislead a caller diagnosing a
/// non-empty-directory failure.
pub fn io_error_to_posix(e: &io::Error) -> PosixError {
    // Primary: match Rust's stable ErrorKind set.
    match e.kind() {
        io::ErrorKind::NotFound => return PosixError::Enoent,
        io::ErrorKind::PermissionDenied => return PosixError::Eacces,
        io::ErrorKind::AlreadyExists => return PosixError::Eexist,
        io::ErrorKind::WouldBlock => return PosixError::Eagain,
        io::ErrorKind::InvalidInput => return PosixError::Einval,
        io::ErrorKind::TimedOut => return PosixError::Eio, // ETIMEDOUT: no variant; Eio fallback
        io::ErrorKind::WriteZero => return PosixError::Enospc,
        io::ErrorKind::Interrupted => return PosixError::Eintr,
        io::ErrorKind::BrokenPipe => return PosixError::Epipe,
        io::ErrorKind::OutOfMemory => return PosixError::Enomem,
        io::ErrorKind::IsADirectory => return PosixError::Eisdir,
        io::ErrorKind::NotADirectory => return PosixError::Enotdir,
        // ENOTEMPTY: not in OTP's posix() type (file.erl:315-333). Round-trip
        // faithfully as PosixError::Other("enotempty") via from_atom_str.
        io::ErrorKind::DirectoryNotEmpty => return PosixError::Other("enotempty".to_owned()),
        io::ErrorKind::ReadOnlyFilesystem => return PosixError::Erofs,
        // FilesystemLoop is unstable (io_error_more, #86442); ELOOP (40) is
        // handled below via the raw OS error code.
        io::ErrorKind::FileTooLarge => return PosixError::Efbig,
        io::ErrorKind::CrossesDevices => return PosixError::Exdev,
        io::ErrorKind::TooManyLinks => return PosixError::Emlink,
        io::ErrorKind::InvalidFilename => return PosixError::Enametoolong,
        io::ErrorKind::StorageFull => return PosixError::Enospc,
        io::ErrorKind::Unsupported => return PosixError::Enotsup,
        // Other: fall through to OS code.
        io::ErrorKind::Other => {}
        // Non-exhaustive: fall through to OS code for all other kinds.
        _ => {}
    }

    // Secondary: raw OS error code (Linux errno numbers, stable ABI).
    if let Some(code) = e.raw_os_error() {
        match code {
            // errno 1: EPERM
            1 => return PosixError::Eperm,
            // errno 3: ESRCH
            3 => return PosixError::Esrch,
            // errno 6: ENXIO
            6 => return PosixError::Enxio,
            // errno 9: EBADF
            9 => return PosixError::Ebadf,
            // errno 12: ENOMEM
            12 => return PosixError::Enomem,
            // errno 16: EBUSY
            16 => return PosixError::Ebusy,
            // errno 18: EXDEV
            18 => return PosixError::Exdev,
            // errno 19: ENODEV
            19 => return PosixError::Enodev,
            // errno 20: ENOTDIR
            20 => return PosixError::Enotdir,
            // errno 21: EISDIR
            21 => return PosixError::Eisdir,
            // errno 22: EINVAL
            22 => return PosixError::Einval,
            // errno 23: ENFILE (too many open files in system)
            23 => return PosixError::Enfile,
            // errno 24: EMFILE (too many open files)
            24 => return PosixError::Emfile,
            // errno 27: EFBIG
            27 => return PosixError::Efbig,
            // errno 28: ENOSPC
            28 => return PosixError::Enospc,
            // errno 30: EROFS
            30 => return PosixError::Erofs,
            // errno 31: EMLINK
            31 => return PosixError::Emlink,
            // errno 34: ERANGE
            34 => return PosixError::Erange,
            // errno 36: ENAMETOOLONG
            36 => return PosixError::Enametoolong,
            // errno 38: ENOSYS
            38 => return PosixError::Enosys,
            // errno 39: ENOTEMPTY -- not in OTP's posix() type (file.erl:315-333).
            // Round-trip faithfully as PosixError::Other("enotempty") via from_atom_str.
            39 => return PosixError::Other("enotempty".to_owned()),
            // errno 40: ELOOP
            40 => return PosixError::Eloop,
            // errno 75: EOVERFLOW
            75 => return PosixError::Eoverflow,
            _ => {}
        }
    }

    PosixError::Eio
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
    fn permission_denied_maps_to_eacces() {
        assert_eq!(
            io_error_to_posix(&kind_err(io::ErrorKind::PermissionDenied)),
            PosixError::Eacces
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

    #[test]
    fn raw_enospc_maps_to_enospc() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(28)),
            PosixError::Enospc
        );
    }

    #[test]
    fn raw_eloop_maps_to_eloop() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(40)),
            PosixError::Eloop
        );
    }

    #[test]
    fn raw_emfile_maps_to_emfile() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(24)),
            PosixError::Emfile
        );
    }

    #[test]
    fn raw_erofs_maps_to_erofs() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(30)),
            PosixError::Erofs
        );
    }

    #[test]
    fn unknown_maps_to_eio() {
        assert_eq!(
            io_error_to_posix(&io::Error::other("mystery")),
            PosixError::Eio
        );
    }

    #[test]
    fn directory_not_empty_maps_to_other_enotempty() {
        // DirectoryNotEmpty (ENOTEMPTY) is not in OTP's posix() type set
        // (file.erl:315-333). We map it to PosixError::Other("enotempty") so
        // it round-trips faithfully through from_atom_str rather than
        // misleading callers with eacces ("permission denied").
        assert_eq!(
            io_error_to_posix(&kind_err(io::ErrorKind::DirectoryNotEmpty)),
            PosixError::Other("enotempty".to_owned())
        );
    }

    #[test]
    fn raw_enotempty_maps_to_other_enotempty() {
        assert_eq!(
            io_error_to_posix(&io::Error::from_raw_os_error(39)),
            PosixError::Other("enotempty".to_owned())
        );
    }
}
