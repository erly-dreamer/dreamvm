//! `errno` names, I/O reasons and the message-flag table.

use std::io;

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

/// The symbolic name of a Linux `errno`, lowercased, as `erl_errno_id` (and
/// glibc's `strerrorname_np`) reports it.
///
/// The table is exhaustive rather than a curated subset: a missing entry is
/// not a missing feature but a *wrong* answer, and the earlier partial table
/// silently renamed every unlisted error `einval` -- so `socket:ioctl/3` on a
/// device that does not exist reported `einval` where OTP reports `enodev`.
#[cfg(target_os = "linux")]
pub(crate) fn errno_name(code: i32) -> Option<&'static str> {
    match code {
        libc::EPERM => Some("eperm"),
        libc::ENOENT => Some("enoent"),
        libc::ESRCH => Some("esrch"),
        libc::EINTR => Some("eintr"),
        libc::EIO => Some("eio"),
        libc::ENXIO => Some("enxio"),
        libc::E2BIG => Some("e2big"),
        libc::ENOEXEC => Some("enoexec"),
        libc::EBADF => Some("ebadf"),
        libc::ECHILD => Some("echild"),
        libc::EAGAIN => Some("eagain"),
        libc::ENOMEM => Some("enomem"),
        libc::EACCES => Some("eacces"),
        libc::EFAULT => Some("efault"),
        libc::ENOTBLK => Some("enotblk"),
        libc::EBUSY => Some("ebusy"),
        libc::EEXIST => Some("eexist"),
        libc::EXDEV => Some("exdev"),
        libc::ENODEV => Some("enodev"),
        libc::ENOTDIR => Some("enotdir"),
        libc::EISDIR => Some("eisdir"),
        libc::EINVAL => Some("einval"),
        libc::ENFILE => Some("enfile"),
        libc::EMFILE => Some("emfile"),
        libc::ENOTTY => Some("enotty"),
        libc::ETXTBSY => Some("etxtbsy"),
        libc::EFBIG => Some("efbig"),
        libc::ENOSPC => Some("enospc"),
        libc::ESPIPE => Some("espipe"),
        libc::EROFS => Some("erofs"),
        libc::EMLINK => Some("emlink"),
        libc::EPIPE => Some("epipe"),
        libc::EDOM => Some("edom"),
        libc::ERANGE => Some("erange"),
        libc::EDEADLK => Some("edeadlk"),
        libc::ENAMETOOLONG => Some("enametoolong"),
        libc::ENOLCK => Some("enolck"),
        libc::ENOSYS => Some("enosys"),
        libc::ENOTEMPTY => Some("enotempty"),
        libc::ELOOP => Some("eloop"),
        libc::ENOMSG => Some("enomsg"),
        libc::EIDRM => Some("eidrm"),
        libc::ECHRNG => Some("echrng"),
        libc::EL2NSYNC => Some("el2nsync"),
        libc::EL3HLT => Some("el3hlt"),
        libc::EL3RST => Some("el3rst"),
        libc::ELNRNG => Some("elnrng"),
        libc::EUNATCH => Some("eunatch"),
        libc::ENOCSI => Some("enocsi"),
        libc::EL2HLT => Some("el2hlt"),
        libc::EBADE => Some("ebade"),
        libc::EBADR => Some("ebadr"),
        libc::EXFULL => Some("exfull"),
        libc::ENOANO => Some("enoano"),
        libc::EBADRQC => Some("ebadrqc"),
        libc::EBADSLT => Some("ebadslt"),
        libc::EBFONT => Some("ebfont"),
        libc::ENOSTR => Some("enostr"),
        libc::ENODATA => Some("enodata"),
        libc::ETIME => Some("etime"),
        libc::ENOSR => Some("enosr"),
        libc::ENONET => Some("enonet"),
        libc::ENOPKG => Some("enopkg"),
        libc::EREMOTE => Some("eremote"),
        libc::ENOLINK => Some("enolink"),
        libc::EADV => Some("eadv"),
        libc::ESRMNT => Some("esrmnt"),
        libc::ECOMM => Some("ecomm"),
        libc::EPROTO => Some("eproto"),
        libc::EMULTIHOP => Some("emultihop"),
        libc::EDOTDOT => Some("edotdot"),
        libc::EBADMSG => Some("ebadmsg"),
        libc::EOVERFLOW => Some("eoverflow"),
        libc::ENOTUNIQ => Some("enotuniq"),
        libc::EBADFD => Some("ebadfd"),
        libc::EREMCHG => Some("eremchg"),
        libc::ELIBACC => Some("elibacc"),
        libc::ELIBBAD => Some("elibbad"),
        libc::ELIBSCN => Some("elibscn"),
        libc::ELIBMAX => Some("elibmax"),
        libc::ELIBEXEC => Some("elibexec"),
        libc::EILSEQ => Some("eilseq"),
        libc::ERESTART => Some("erestart"),
        libc::ESTRPIPE => Some("estrpipe"),
        libc::EUSERS => Some("eusers"),
        libc::ENOTSOCK => Some("enotsock"),
        libc::EDESTADDRREQ => Some("edestaddrreq"),
        libc::EMSGSIZE => Some("emsgsize"),
        libc::EPROTOTYPE => Some("eprototype"),
        libc::ENOPROTOOPT => Some("enoprotoopt"),
        libc::EPROTONOSUPPORT => Some("eprotonosupport"),
        libc::ESOCKTNOSUPPORT => Some("esocktnosupport"),
        libc::ENOTSUP => Some("enotsup"),
        libc::EPFNOSUPPORT => Some("epfnosupport"),
        libc::EAFNOSUPPORT => Some("eafnosupport"),
        libc::EADDRINUSE => Some("eaddrinuse"),
        libc::EADDRNOTAVAIL => Some("eaddrnotavail"),
        libc::ENETDOWN => Some("enetdown"),
        libc::ENETUNREACH => Some("enetunreach"),
        libc::ENETRESET => Some("enetreset"),
        libc::ECONNABORTED => Some("econnaborted"),
        libc::ECONNRESET => Some("econnreset"),
        libc::ENOBUFS => Some("enobufs"),
        libc::EISCONN => Some("eisconn"),
        libc::ENOTCONN => Some("enotconn"),
        libc::ESHUTDOWN => Some("eshutdown"),
        libc::ETOOMANYREFS => Some("etoomanyrefs"),
        libc::ETIMEDOUT => Some("etimedout"),
        libc::ECONNREFUSED => Some("econnrefused"),
        libc::EHOSTDOWN => Some("ehostdown"),
        libc::EHOSTUNREACH => Some("ehostunreach"),
        libc::EALREADY => Some("ealready"),
        libc::EINPROGRESS => Some("einprogress"),
        libc::ESTALE => Some("estale"),
        libc::EUCLEAN => Some("euclean"),
        libc::ENOTNAM => Some("enotnam"),
        libc::ENAVAIL => Some("enavail"),
        libc::EISNAM => Some("eisnam"),
        libc::EREMOTEIO => Some("eremoteio"),
        libc::EDQUOT => Some("edquot"),
        libc::ENOMEDIUM => Some("enomedium"),
        libc::EMEDIUMTYPE => Some("emediumtype"),
        libc::ECANCELED => Some("ecanceled"),
        libc::ENOKEY => Some("enokey"),
        libc::EKEYEXPIRED => Some("ekeyexpired"),
        libc::EKEYREVOKED => Some("ekeyrevoked"),
        libc::EKEYREJECTED => Some("ekeyrejected"),
        libc::EOWNERDEAD => Some("eownerdead"),
        libc::ENOTRECOVERABLE => Some("enotrecoverable"),
        libc::ERFKILL => Some("erfkill"),
        libc::EHWPOISON => Some("ehwpoison"),
        _ => None,
    }
}

/// Hosts whose errno set DREAM does not enumerate fall back to the
/// `io::ErrorKind` mapping below.
#[cfg(not(target_os = "linux"))]
pub(crate) fn errno_name(_code: i32) -> Option<&'static str> {
    None
}

/// The static name of an error reason a socket reply carries: `closed`, or
/// a POSIX errno name.
pub(crate) fn static_reason(name: &str) -> Option<&'static str> {
    if name == "closed" {
        return Some("closed");
    }
    (1..4096)
        .filter_map(errno_name)
        .find(|known| *known == name)
}

/// Map an OS error onto the POSIX atom name OTP reports (`erl_errno_id`).
///
/// Shared with the classic `gen_sctp` host, whose error surface is the same
/// POSIX set: the datagram host's narrower mapping folds everything it does not
/// name onto `closed`, which would hide `epipe` on an unknown association and
/// `enetunreach` on an unroutable connect.
pub(crate) fn io_reason(e: &io::Error) -> &'static str {
    use io::ErrorKind::*;
    // OTP names an error by its symbolic errno, lowercased, for every value
    // the platform defines. `io::ErrorKind` cannot do that: it folds `EPERM`
    // and `EACCES` into one kind and has no variant at all for `ENOTTY`,
    // `ENODEV`, or `ENOTSOCK`. Consult the errno first so an unfamiliar host
    // error keeps its own name instead of being renamed `einval`.
    if let Some(code) = e.raw_os_error()
        && let Some(name) = errno_name(code)
    {
        return name;
    }
    match e.kind() {
        ConnectionRefused => "econnrefused",
        ConnectionReset => "econnreset",
        ConnectionAborted => "econnaborted",
        AddrInUse => "eaddrinuse",
        AddrNotAvailable => "eaddrnotavail",
        NotConnected => "enotconn",
        BrokenPipe => "epipe",
        TimedOut => "etimedout",
        PermissionDenied => "eacces",
        NotFound => "enoent",
        WouldBlock => "eagain",
        UnexpectedEof => "closed",
        _ => match e.raw_os_error() {
            Some(24) => "emfile",
            Some(111) => "econnrefused",
            Some(101) => "enetunreach",
            Some(113) => "ehostunreach",
            Some(code) if code == libc::EPROTONOSUPPORT => "eprotonosupport",
            Some(code) if code == libc::ENOPROTOOPT => "enoprotoopt",
            Some(code) if code == libc::EOPNOTSUPP => "enotsup",
            Some(code) if code == libc::EMSGSIZE => "emsgsize",
            Some(code) if code == libc::ENAMETOOLONG => "enametoolong",
            _ => "einval",
        },
    }
}

#[cfg(target_os = "linux")]
pub(crate) const MSG_FLAG_TABLE: &[(&str, i32)] = &[
    ("cmsg_cloexec", libc::MSG_CMSG_CLOEXEC),
    ("confirm", libc::MSG_CONFIRM),
    ("ctrunc", libc::MSG_CTRUNC),
    ("dontroute", libc::MSG_DONTROUTE),
    ("eor", libc::MSG_EOR),
    ("errqueue", libc::MSG_ERRQUEUE),
    ("more", libc::MSG_MORE),
    ("nosignal", libc::MSG_NOSIGNAL),
    ("oob", libc::MSG_OOB),
    ("peek", libc::MSG_PEEK),
    ("trunc", libc::MSG_TRUNC),
    // Linux exposes MSG_NOTIFICATION only through the optional SCTP headers,
    // which DREAM does not link against; it opens SCTP descriptors through
    // plain `socket(2)` and never asks for association notifications. OTP's
    // encoder likewise recognizes the name with value zero when its build
    // lacks that feature.
    ("notification", 0),
];

#[cfg(not(target_os = "linux"))]
pub(crate) const MSG_FLAG_TABLE: &[(&str, i32)] = &[
    ("cmsg_cloexec", 0),
    ("confirm", 0),
    ("ctrunc", 0),
    ("dontroute", 0),
    ("eor", 0),
    ("errqueue", 0),
    ("more", 0),
    ("nosignal", 0),
    ("oob", 0),
    ("peek", 0),
    ("trunc", 0),
    ("notification", 0),
];
