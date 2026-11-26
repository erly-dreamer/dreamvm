//! Target-qualified POSIX `errno` to OTP reason atom names (`erl_errno_id`).
//!
//! Single crate-local authority shared by the filesystem, networking, and port adapters.
//! Mirrors `erts/emulator/beam/erl_errno_str.c` using the target platform's
//! own `libc::E*` constants so numbers never borrow another OS's ABI:
//! - `ENOTSUP` precedes `EOPNOTSUPP`, so Linux/Android (where both share code
//!   `95`) report `"enotsup"` as ERTS does while BSD/Apple targets (where
//!   `EOPNOTSUPP != ENOTSUP`) report `"eopnotsupp"` distinctly.
//! - Linux/Android-only and BSD/Apple-only constants are target-gated so the
//!   crate compiles cleanly across Unix targets without missing symbols.
//! - Unassigned or non-Unix codes return `None` so callers emit `errno_<N>` or
//!   fall back to `ErrorKind`.

#![forbid(unsafe_code)]

/// Map a host POSIX `errno` integer to OTP's lowercase `erl_errno_id` atom
/// spelling (`"enoent"`, `"eacces"`, `"epipe"`, etc.), or `None` when the
/// platform does not name it.
#[cfg(unix)]
pub(crate) fn errno_name(code: i32) -> Option<&'static str> {
    Some(match code {
        libc::EPERM => "eperm",
        libc::ENOENT => "enoent",
        libc::ESRCH => "esrch",
        libc::EINTR => "eintr",
        libc::EIO => "eio",
        libc::ENXIO => "enxio",
        libc::E2BIG => "e2big",
        libc::ENOEXEC => "enoexec",
        libc::EBADF => "ebadf",
        libc::ECHILD => "echild",
        libc::EAGAIN => "eagain",
        libc::ENOMEM => "enomem",
        libc::EACCES => "eacces",
        libc::EFAULT => "efault",
        libc::ENOTBLK => "enotblk",
        libc::EBUSY => "ebusy",
        libc::EEXIST => "eexist",
        libc::EXDEV => "exdev",
        libc::ENODEV => "enodev",
        libc::ENOTDIR => "enotdir",
        libc::EISDIR => "eisdir",
        libc::EINVAL => "einval",
        libc::ENFILE => "enfile",
        libc::EMFILE => "emfile",
        libc::ENOTTY => "enotty",
        libc::ETXTBSY => "etxtbsy",
        libc::EFBIG => "efbig",
        libc::ENOSPC => "enospc",
        libc::ESPIPE => "espipe",
        libc::EROFS => "erofs",
        libc::EMLINK => "emlink",
        libc::EPIPE => "epipe",
        libc::EDOM => "edom",
        libc::ERANGE => "erange",
        libc::EDEADLK => "edeadlk",
        libc::ENAMETOOLONG => "enametoolong",
        libc::ENOLCK => "enolck",
        libc::ENOSYS => "enosys",
        libc::ENOTEMPTY => "enotempty",
        libc::ELOOP => "eloop",
        libc::ENOMSG => "enomsg",
        libc::EIDRM => "eidrm",
        libc::EREMOTE => "eremote",
        #[cfg(not(target_os = "openbsd"))]
        libc::ENOLINK => "enolink",
        libc::EPROTO => "eproto",
        #[cfg(not(target_os = "openbsd"))]
        libc::EMULTIHOP => "emultihop",
        libc::EBADMSG => "ebadmsg",
        libc::EOVERFLOW => "eoverflow",
        libc::EILSEQ => "eilseq",
        libc::EUSERS => "eusers",
        libc::ENOTSOCK => "enotsock",
        libc::EDESTADDRREQ => "edestaddrreq",
        libc::EMSGSIZE => "emsgsize",
        libc::EPROTOTYPE => "eprototype",
        libc::ENOPROTOOPT => "enoprotoopt",
        libc::EPROTONOSUPPORT => "eprotonosupport",
        libc::ESOCKTNOSUPPORT => "esocktnosupport",
        // ENOTSUP and EOPNOTSUPP share code 95 on Linux; ERTS lists ENOTSUP
        // first (`erl_errno_str.c:1078-1085`), so `"enotsup"` wins there while
        // Unix targets with a distinct `EOPNOTSUPP` map it in the fallback arm.
        libc::ENOTSUP => "enotsup",
        libc::EPFNOSUPPORT => "epfnosupport",
        libc::EAFNOSUPPORT => "eafnosupport",
        libc::EADDRINUSE => "eaddrinuse",
        libc::EADDRNOTAVAIL => "eaddrnotavail",
        libc::ENETDOWN => "enetdown",
        libc::ENETUNREACH => "enetunreach",
        libc::ENETRESET => "enetreset",
        libc::ECONNABORTED => "econnaborted",
        libc::ECONNRESET => "econnreset",
        libc::ENOBUFS => "enobufs",
        libc::EISCONN => "eisconn",
        libc::ENOTCONN => "enotconn",
        libc::ESHUTDOWN => "eshutdown",
        libc::ETOOMANYREFS => "etoomanyrefs",
        libc::ETIMEDOUT => "etimedout",
        libc::ECONNREFUSED => "econnrefused",
        libc::EHOSTDOWN => "ehostdown",
        libc::EHOSTUNREACH => "ehostunreach",
        libc::EALREADY => "ealready",
        libc::EINPROGRESS => "einprogress",
        libc::ESTALE => "estale",
        libc::EDQUOT => "edquot",
        libc::ECANCELED => "ecanceled",
        libc::EOWNERDEAD => "eownerdead",
        libc::ENOTRECOVERABLE => "enotrecoverable",
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        libc::EFTYPE => "eftype",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ECHRNG => "echrng",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EL2NSYNC => "el2nsync",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EL3HLT => "el3hlt",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EL3RST => "el3rst",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ELNRNG => "elnrng",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EUNATCH => "eunatch",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENOCSI => "enocsi",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EL2HLT => "el2hlt",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EBADE => "ebade",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EBADR => "ebadr",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EXFULL => "exfull",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENOANO => "enoano",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EBADRQC => "ebadrqc",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EBADSLT => "ebadslt",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EBFONT => "ebfont",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENOSTR => "enostr",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENODATA => "enodata",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ETIME => "etime",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENOSR => "enosr",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENONET => "enonet",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENOPKG => "enopkg",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EADV => "eadv",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ESRMNT => "esrmnt",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ECOMM => "ecomm",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EDOTDOT => "edotdot",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENOTUNIQ => "enotuniq",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EBADFD => "ebadfd",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EREMCHG => "eremchg",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ELIBACC => "elibacc",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ELIBBAD => "elibbad",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ELIBSCN => "elibscn",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ELIBMAX => "elibmax",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ELIBEXEC => "elibexec",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ERESTART => "erestart",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ESTRPIPE => "estrpipe",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EUCLEAN => "euclean",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENOTNAM => "enotnam",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENAVAIL => "enavail",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EISNAM => "eisnam",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EREMOTEIO => "eremoteio",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENOMEDIUM => "enomedium",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EMEDIUMTYPE => "emediumtype",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ENOKEY => "enokey",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EKEYEXPIRED => "ekeyexpired",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EKEYREVOKED => "ekeyrevoked",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EKEYREJECTED => "ekeyrejected",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::ERFKILL => "erfkill",
        #[cfg(any(target_os = "linux", target_os = "android"))]
        libc::EHWPOISON => "ehwpoison",
        _ => {
            if code == libc::EOPNOTSUPP {
                return Some("eopnotsupp");
            }
            return None;
        }
    })
}

/// Non-Unix targets do not supply POSIX errno integers.
#[cfg(not(unix))]
pub(crate) fn errno_name(_code: i32) -> Option<&'static str> {
    None
}
