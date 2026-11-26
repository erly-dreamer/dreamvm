//! `errno` to POSIX reason atom, the way ERTS names them.
//!
//! Every `{error, Reason}` a file or sendfile BIF hands back names the errno
//! the syscall actually set. C BEAM builds that atom in one place --
//! `erl_errno_id()` (`erts/emulator/beam/erl_errno_str.c`) -- and every driver
//! and NIF that reports an OS error routes through it. The name is the errno
//! macro's own spelling, lowercased, with `errno_<N>` for codes the platform
//! does not name.

use erly_symbols::Atom;
use rustix::io::Errno;

/// The reason atom name for an errno, as `erl_errno_id` would render it.
///
/// An errno the platform does not name becomes `errno_<N>`, matching
/// `write_unknown_errno`.
fn reason_name(e: Errno) -> ReasonName {
    let code = e.raw_os_error();
    match crate::errno::errno_name(code) {
        Some(name) => ReasonName::Known(name),
        None => ReasonName::Unknown(format!("errno_{code}")),
    }
}

/// A reason name that is either static (the mapped case) or owned (the
/// `errno_<N>` fallback).
enum ReasonName {
    Known(&'static str),
    Unknown(String),
}

impl ReasonName {
    fn as_str(&self) -> &str {
        match self {
            Self::Known(name) => name,
            Self::Unknown(name) => name.as_str(),
        }
    }
}

/// Map an errno straight to its reason [`Atom`].
pub(crate) fn errno_to_atom(e: Errno) -> Atom {
    Atom::from_utf8(reason_name(e).as_str().as_bytes()).expect("posix reason atom")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_errnos_keep_their_own_atom() {
        for (errno, want) in [
            (Errno::CONNRESET, "econnreset"),
            (Errno::CONNREFUSED, "econnrefused"),
            (Errno::TIMEDOUT, "etimedout"),
            (Errno::HOSTUNREACH, "ehostunreach"),
            (Errno::NETDOWN, "enetdown"),
            (Errno::PIPE, "epipe"),
        ] {
            assert_eq!(errno_to_atom(errno).as_str(), want);
        }
    }

    #[test]
    fn file_errnos_keep_their_own_atom() {
        assert_eq!(errno_to_atom(Errno::NOENT).as_str(), "enoent");
        assert_eq!(errno_to_atom(Errno::ACCESS).as_str(), "eacces");
        assert_eq!(errno_to_atom(Errno::ISDIR).as_str(), "eisdir");
        assert_eq!(errno_to_atom(Errno::NOSPC).as_str(), "enospc");
    }

    #[test]
    fn notsup_resolves_to_the_name_erts_has_always_used() {
        // ENOTSUP == EOPNOTSUPP == 95 on Linux. `errno_name`'s explicit switch
        // lists ENOTSUP first (erl_errno_str.c:1078-1085), so that is the atom
        // C BEAM reports even though strerrorname_np(95) answers EOPNOTSUPP.
        assert_eq!(errno_to_atom(Errno::NOTSUP).as_str(), "enotsup");
        assert_eq!(errno_to_atom(Errno::OPNOTSUPP).as_str(), "enotsup");
    }

    #[test]
    fn an_unnamed_errno_reports_its_number_rather_than_a_neighbour() {
        // Linux assigns neither 41 nor 58; glibc's strerrorname_np answers
        // NULL and ERTS falls back to write_unknown_errno's "errno_%d".
        assert_eq!(
            errno_to_atom(Errno::from_raw_os_error(41)).as_str(),
            "errno_41"
        );
        assert_eq!(
            errno_to_atom(Errno::from_raw_os_error(58)).as_str(),
            "errno_58"
        );
    }
}
