//! The classic `inet_drv` error reason shared by TCP, UDP, and the active
//! readers.
//!
//! `inet_drv.c` names every host error with `erl_errno_id`, so a classic
//! socket answers `{error, Reason}` with the symbolic errno for any value the
//! platform defines. Only an error that carries no errno -- an address the
//! builder rejected, an unsupported host feature, a closed stream -- falls to
//! a kind-based name, and an unnamed error folds onto `closed`.

use erly_symbols::Atom;

/// The reason name for a host I/O error on a classic socket.
pub(crate) fn classic_error_name(error: &std::io::Error) -> &'static str {
    use std::io::ErrorKind;
    // The errno the host set is finer than `ErrorKind`: `EPERM` and `EACCES`
    // share `PermissionDenied`, and `EMSGSIZE` has no kind at all.
    if let Some(name) = error.raw_os_error().and_then(crate::socket_nif::errno_name) {
        return name;
    }
    match error.kind() {
        ErrorKind::AddrInUse => "eaddrinuse",
        ErrorKind::ConnectionRefused => "econnrefused",
        ErrorKind::ConnectionReset => "econnreset",
        ErrorKind::ConnectionAborted => "econnaborted",
        ErrorKind::TimedOut => "etimedout",
        ErrorKind::NotConnected => "enotconn",
        ErrorKind::PermissionDenied => "eacces",
        // `inet_drv.c:inet_set_address` refuses an address the builder
        // rejected with `str_einval`; a target with no truthful ancillary
        // host reports the same way as a host `ENOPROTOOPT` option.
        ErrorKind::InvalidInput | ErrorKind::Unsupported => "einval",
        _ => "closed",
    }
}

/// Translate a host socket error to the original classic errno atom.
///
/// # Panics
/// Panics if the framework's ASCII errno catalog contains an invalid atom.
#[doc(hidden)]
pub fn classic_error_atom(error: &std::io::Error) -> Atom {
    Atom::from_utf8(classic_error_name(error).as_bytes()).expect("valid ASCII errno atom")
}

#[cfg(test)]
mod tests {
    use super::classic_error_name;
    use std::io::{Error, ErrorKind};

    fn errno(code: i32) -> &'static str {
        classic_error_name(&Error::from_raw_os_error(code))
    }

    #[test]
    fn host_errno_keeps_its_own_name() {
        assert_eq!(errno(libc::EPERM), "eperm");
        assert_eq!(errno(libc::EACCES), "eacces");
        assert_eq!(errno(libc::EMFILE), "emfile");
        assert_eq!(errno(libc::EMSGSIZE), "emsgsize");
        assert_eq!(errno(libc::ENOPROTOOPT), "enoprotoopt");
        assert_eq!(errno(libc::EDEADLK), "edeadlk");
    }

    #[test]
    fn errorless_failures_use_the_kind() {
        assert_eq!(
            classic_error_name(&Error::new(ErrorKind::InvalidInput, "bad address")),
            "einval"
        );
        assert_eq!(
            classic_error_name(&Error::new(ErrorKind::UnexpectedEof, "eof")),
            "closed"
        );
        assert_eq!(classic_error_name(&Error::other("opaque")), "closed");
    }
}
