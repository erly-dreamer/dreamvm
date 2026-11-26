//! `errno` names, I/O reasons and the message-flag table.

use std::io;

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

pub(crate) use crate::errno::errno_name;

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
        _ => "einval",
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
