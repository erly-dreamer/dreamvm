//! `errno` to POSIX reason atom, the way ERTS names them.
//!
//! Every `{error, Reason}` a file or sendfile BIF hands back names the errno
//! the syscall actually set. C BEAM builds that atom in one place --
//! `erl_errno_id()` (`erts/emulator/beam/erl_errno_str.c`) -- and every driver
//! and NIF that reports an OS error routes through it: `inet_drv.c:2255`,
//! `io.c:7240`, `prim_tty_nif.c:218`, `unix_socket_syncio.c:2717`. The name is
//! the errno macro's own spelling, lowercased.
//!
//! Two details of that function are load-bearing here.
//!
//! **An unknown errno is not folded into a neighbour.** `erl_errno_id` falls
//! back to `write_unknown_errno`, which formats `ERTS_UNKNOWN_ERRNO_FORMAT`
//! (`"errno_%d"`, `erl_errno_str.c:47`). C BEAM would rather hand you
//! `errno_41` than a plausible-looking lie, and so does DREAM. Collapsing an
//! unmapped code into `eio` fabricates a typed value from an untyped one, the
//! shape `docs/stewardship/resilience.md` rules out at a format boundary.
//!
//! **Collisions resolve to the name ERTS has always used.** On Linux
//! `ENOTSUP == EOPNOTSUPP == 95`; `errno_name`'s explicit switch lists
//! `ENOTSUP` first (`erl_errno_str.c:1078-1085`) and therefore wins, even
//! though glibc's `strerrorname_np(95)` answers `"EOPNOTSUPP"`. `EAGAIN` (11)
//! and `EDEADLK` (35) win their collisions the same way, and there glibc
//! agrees.
//!
//! The table below is the Linux errno set as `strerrorname_np` reports it on
//! the pinned toolchain's host, with the `ENOTSUP` collision applied. Codes 41
//! and 58 are deliberately absent: Linux does not assign them, glibc answers
//! `NULL`, and ERTS renders them `errno_41` / `errno_58`.

use erly_file::PosixError;
use erly_symbols::Atom;
use rustix::io::Errno;

/// The ERTS spelling of an errno code, or `None` when the platform does not
/// name it.
///
/// Mirrors `errno_name()` in `erts/emulator/beam/erl_errno_str.c`, already
/// lowercased (ERTS lowercases through `tolower_copy_estring`).
fn errno_name(code: i32) -> Option<&'static str> {
    Some(match code {
        1 => "eperm",
        2 => "enoent",
        3 => "esrch",
        4 => "eintr",
        5 => "eio",
        6 => "enxio",
        7 => "e2big",
        8 => "enoexec",
        9 => "ebadf",
        10 => "echild",
        11 => "eagain",
        12 => "enomem",
        13 => "eacces",
        14 => "efault",
        15 => "enotblk",
        16 => "ebusy",
        17 => "eexist",
        18 => "exdev",
        19 => "enodev",
        20 => "enotdir",
        21 => "eisdir",
        22 => "einval",
        23 => "enfile",
        24 => "emfile",
        25 => "enotty",
        26 => "etxtbsy",
        27 => "efbig",
        28 => "enospc",
        29 => "espipe",
        30 => "erofs",
        31 => "emlink",
        32 => "epipe",
        33 => "edom",
        34 => "erange",
        35 => "edeadlk",
        36 => "enametoolong",
        37 => "enolck",
        38 => "enosys",
        39 => "enotempty",
        40 => "eloop",
        42 => "enomsg",
        43 => "eidrm",
        44 => "echrng",
        45 => "el2nsync",
        46 => "el3hlt",
        47 => "el3rst",
        48 => "elnrng",
        49 => "eunatch",
        50 => "enocsi",
        51 => "el2hlt",
        52 => "ebade",
        53 => "ebadr",
        54 => "exfull",
        55 => "enoano",
        56 => "ebadrqc",
        57 => "ebadslt",
        59 => "ebfont",
        60 => "enostr",
        61 => "enodata",
        62 => "etime",
        63 => "enosr",
        64 => "enonet",
        65 => "enopkg",
        66 => "eremote",
        67 => "enolink",
        68 => "eadv",
        69 => "esrmnt",
        70 => "ecomm",
        71 => "eproto",
        72 => "emultihop",
        73 => "edotdot",
        74 => "ebadmsg",
        75 => "eoverflow",
        76 => "enotuniq",
        77 => "ebadfd",
        78 => "eremchg",
        79 => "elibacc",
        80 => "elibbad",
        81 => "elibscn",
        82 => "elibmax",
        83 => "elibexec",
        84 => "eilseq",
        85 => "erestart",
        86 => "estrpipe",
        87 => "eusers",
        88 => "enotsock",
        89 => "edestaddrreq",
        90 => "emsgsize",
        91 => "eprototype",
        92 => "enoprotoopt",
        93 => "eprotonosupport",
        94 => "esocktnosupport",
        // ENOTSUP and EOPNOTSUPP share this code on Linux; ERTS answers with
        // the first name in `errno_name`'s explicit switch.
        95 => "enotsup",
        96 => "epfnosupport",
        97 => "eafnosupport",
        98 => "eaddrinuse",
        99 => "eaddrnotavail",
        100 => "enetdown",
        101 => "enetunreach",
        102 => "enetreset",
        103 => "econnaborted",
        104 => "econnreset",
        105 => "enobufs",
        106 => "eisconn",
        107 => "enotconn",
        108 => "eshutdown",
        109 => "etoomanyrefs",
        110 => "etimedout",
        111 => "econnrefused",
        112 => "ehostdown",
        113 => "ehostunreach",
        114 => "ealready",
        115 => "einprogress",
        116 => "estale",
        117 => "euclean",
        118 => "enotnam",
        119 => "enavail",
        120 => "eisnam",
        121 => "eremoteio",
        122 => "edquot",
        123 => "enomedium",
        124 => "emediumtype",
        125 => "ecanceled",
        126 => "enokey",
        127 => "ekeyexpired",
        128 => "ekeyrevoked",
        129 => "ekeyrejected",
        130 => "eownerdead",
        131 => "enotrecoverable",
        132 => "erfkill",
        133 => "ehwpoison",
        _ => return None,
    })
}

/// The reason atom name for an errno, as `erl_errno_id` would render it.
///
/// An errno the platform does not name becomes `errno_<N>`, matching
/// `write_unknown_errno`.
fn reason_name(e: Errno) -> ReasonName {
    let code = e.raw_os_error();
    match errno_name(code) {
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

/// Map an errno to the [`PosixError`] carrying its ERTS reason atom.
///
/// A code outside `erly_file`'s `posix()` enumeration -- every socket errno
/// `sendfile(2)` can raise, and the `errno_<N>` fallback -- round-trips
/// through [`PosixError::Other`], which renders verbatim.
pub(crate) fn errno_to_posix(e: Errno) -> PosixError {
    PosixError::from_atom_str(reason_name(e).as_str())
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
        // Probed on OTP 29.0.5: inet_drv.c routes sendfile failures through
        // erl_errno_id, so a reset connection surfaces as `econnreset`, not a
        // generic `eio`.
        for (errno, want) in [
            (Errno::CONNRESET, "econnreset"),
            (Errno::CONNREFUSED, "econnrefused"),
            (Errno::TIMEDOUT, "etimedout"),
            (Errno::HOSTUNREACH, "ehostunreach"),
            (Errno::NETDOWN, "enetdown"),
            (Errno::PIPE, "epipe"),
        ] {
            assert_eq!(errno_to_posix(errno).to_atom_str(), want);
        }
    }

    #[test]
    fn file_errnos_map_to_typed_posix_variants() {
        assert_eq!(errno_to_posix(Errno::NOENT), PosixError::Enoent);
        assert_eq!(errno_to_posix(Errno::ACCESS), PosixError::Eacces);
        assert_eq!(errno_to_posix(Errno::ISDIR), PosixError::Eisdir);
        assert_eq!(errno_to_posix(Errno::NOSPC), PosixError::Enospc);
    }

    #[test]
    fn notsup_resolves_to_the_name_erts_has_always_used() {
        // ENOTSUP == EOPNOTSUPP == 95 on Linux. `errno_name`'s explicit switch
        // lists ENOTSUP first (erl_errno_str.c:1078-1085), so that is the atom
        // C BEAM reports even though strerrorname_np(95) answers EOPNOTSUPP.
        assert_eq!(errno_to_posix(Errno::NOTSUP), PosixError::Enotsup);
        assert_eq!(errno_to_posix(Errno::OPNOTSUPP), PosixError::Enotsup);
    }

    #[test]
    fn an_unnamed_errno_reports_its_number_rather_than_a_neighbour() {
        // Linux assigns neither 41 nor 58; glibc's strerrorname_np answers
        // NULL and ERTS falls back to write_unknown_errno's "errno_%d".
        assert_eq!(
            errno_to_posix(Errno::from_raw_os_error(41)).to_atom_str(),
            "errno_41"
        );
        assert_eq!(
            errno_to_posix(Errno::from_raw_os_error(58)).to_atom_str(),
            "errno_58"
        );
    }

    #[test]
    fn atom_and_posix_paths_agree() {
        for errno in [Errno::CONNRESET, Errno::NOENT, Errno::NOTSUP] {
            assert_eq!(
                errno_to_atom(errno).as_str(),
                errno_to_posix(errno).to_atom_str()
            );
        }
    }
}
