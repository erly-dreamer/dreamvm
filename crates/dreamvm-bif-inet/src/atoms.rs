//! Cached `erly_symbols::Atom` values for `dreamvm-bif-inet`.
//!
//! All atoms used as term values are constructed once via `OnceLock` and
//! reused for the lifetime of the process. This avoids repeated heap
//! allocations on hot BIF paths and matches the pattern used throughout
//! the sibling BIF crates.

use std::sync::OnceLock;

use erly_symbols::Atom;

macro_rules! cached_atom {
    ($name:ident, $s:expr) => {
        pub(crate) fn $name() -> Atom {
            static ATOM: OnceLock<Atom> = OnceLock::new();
            ATOM.get_or_init(|| Atom::from_utf8($s.as_bytes()).expect("valid ASCII atom"))
                .clone()
        }
    };
}

cached_atom!(atom_ok, "ok");
cached_atom!(atom_error, "error");
cached_atom!(atom_badarg, "badarg");
cached_atom!(atom_closed, "closed");
cached_atom!(atom_eaddrinuse, "eaddrinuse");
cached_atom!(atom_econnrefused, "econnrefused");
cached_atom!(atom_econnreset, "econnreset");
cached_atom!(atom_timeout, "timeout");
cached_atom!(atom_no_runtime, "no_runtime");
cached_atom!(atom_true, "true");
cached_atom!(atom_false, "false");
cached_atom!(atom_einval, "einval");
cached_atom!(atom_nxdomain, "nxdomain");
cached_atom!(atom_once, "once");
cached_atom!(atom_binary, "binary");
cached_atom!(atom_list, "list");
cached_atom!(atom_eafnosupport, "eafnosupport");
cached_atom!(atom_emfile, "emfile");
cached_atom!(atom_emsgsize, "emsgsize");
cached_atom!(atom_etimedout, "etimedout");
cached_atom!(atom_enotconn, "enotconn");
cached_atom!(atom_eacces, "eacces");
cached_atom!(atom_infinity, "infinity");
cached_atom!(atom_inet_async, "inet_async");
cached_atom!(atom_not_owner, "not_owner");
cached_atom!(atom_inet, "inet");
cached_atom!(atom_inet6, "inet6");
cached_atom!(atom_local, "local");
cached_atom!(atom_unspec, "unspec");
cached_atom!(atom_term, "term");
cached_atom!(atom_port, "port");
cached_atom!(atom_raw, "raw");
cached_atom!(atom_ttl, "ttl");
cached_atom!(atom_tos, "tos");
cached_atom!(atom_tclass, "tclass");

/// The ERTS spelling of a POSIX errno, or `None` when this crate does not name
/// that code.
///
/// C BEAM builds every `{error, Reason}` reason atom in one place --
/// `erl_errno_id()` (`erts/emulator/beam/erl_errno_str.c`) -- and
/// `inet_drv.c:2255` routes the socket errors through it. The name is the
/// errno macro's own spelling, lowercased.
///
/// This is the socket-reachable slice of that table rather than the whole of
/// it. The Unix-domain address paths in particular raise codes that have no
/// `std::io::ErrorKind` of their own, so without a name here they would be
/// reported as `closed`, which is a plausible-looking lie about a socket that
/// was never opened. Codes outside the slice keep the historical `closed`
/// fallback; see [`crate::tcp`]'s `io_error_term`.
///
/// `EOPNOTSUPP` is absent on purpose: on Linux it is the same value as
/// `ENOTSUP`, and `errno_name`'s switch lists `ENOTSUP` first
/// (`erl_errno_str.c:1078-1085`), so that is the name ERTS produces.
pub(crate) fn posix_errno_name(code: i32) -> Option<&'static str> {
    Some(match code {
        libc::EPERM => "eperm",
        libc::ENOENT => "enoent",
        libc::EIO => "eio",
        libc::EBADF => "ebadf",
        libc::ENOMEM => "enomem",
        libc::EEXIST => "eexist",
        libc::ENODEV => "enodev",
        libc::ENOTDIR => "enotdir",
        libc::EISDIR => "eisdir",
        libc::EINVAL => "einval",
        libc::ENFILE => "enfile",
        libc::ENOSPC => "enospc",
        libc::EROFS => "erofs",
        libc::ENAMETOOLONG => "enametoolong",
        libc::ENOSYS => "enosys",
        libc::ELOOP => "eloop",
        libc::ENOTSUP => "enotsup",
        libc::EPROTOTYPE => "eprototype",
        libc::ENOPROTOOPT => "enoprotoopt",
        libc::EPROTONOSUPPORT => "eprotonosupport",
        libc::ESOCKTNOSUPPORT => "esocktnosupport",
        libc::EPFNOSUPPORT => "epfnosupport",
        libc::EADDRNOTAVAIL => "eaddrnotavail",
        libc::ENETUNREACH => "enetunreach",
        libc::ECONNABORTED => "econnaborted",
        libc::ECONNRESET => "econnreset",
        libc::ENOBUFS => "enobufs",
        libc::EISCONN => "eisconn",
        libc::EDESTADDRREQ => "edestaddrreq",
        libc::ENOTSOCK => "enotsock",
        libc::EHOSTUNREACH => "ehostunreach",
        _ => return None,
    })
}

/// Build the ERTS reason atom for `code`, or `None` when this crate does not
/// name it. See [`posix_errno_name`].
pub(crate) fn posix_errno_atom(code: i32) -> Option<Atom> {
    posix_errno_name(code)
        .map(|name| Atom::from_utf8(name.as_bytes()).expect("valid ASCII errno atom"))
}
