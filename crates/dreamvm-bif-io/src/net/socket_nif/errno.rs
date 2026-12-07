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

/// Defines `$name` as the host's `libc::$flag` where `$hosts` define it and as `0`
/// everywhere else, as `prim_socket_nif.c`'s `esock_msg_flags` does with `#ifdef`.
macro_rules! host_msg_flag {
    ($name:ident, $flag:ident, $hosts:meta) => {
        #[cfg($hosts)]
        const $name: i32 = libc::$flag;
        #[cfg(not($hosts))]
        const $name: i32 = 0;
    };
}

/// Every Unix target `libc` defines the portable `MSG_*` flags for.
macro_rules! posix_msg_flag {
    ($name:ident, $flag:ident) => {
        host_msg_flag!(
            $name,
            $flag,
            any(
                target_os = "linux",
                target_os = "android",
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "dragonfly",
                target_os = "netbsd",
                target_os = "openbsd",
                target_os = "illumos",
                target_os = "solaris"
            )
        );
    };
}

host_msg_flag!(
    CMSG_CLOEXEC,
    MSG_CMSG_CLOEXEC,
    any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "illumos"
    )
);
host_msg_flag!(
    CONFIRM,
    MSG_CONFIRM,
    any(target_os = "linux", target_os = "android")
);
posix_msg_flag!(CTRUNC, MSG_CTRUNC);
posix_msg_flag!(DONTROUTE, MSG_DONTROUTE);
posix_msg_flag!(EOR, MSG_EOR);
host_msg_flag!(
    ERRQUEUE,
    MSG_ERRQUEUE,
    any(target_os = "linux", target_os = "android")
);
host_msg_flag!(
    MORE,
    MSG_MORE,
    any(target_os = "linux", target_os = "android")
);
posix_msg_flag!(NOSIGNAL, MSG_NOSIGNAL);
posix_msg_flag!(OOB, MSG_OOB);
posix_msg_flag!(PEEK, MSG_PEEK);
posix_msg_flag!(TRUNC, MSG_TRUNC);

/// The `send`/`recv` flag names and the host's values for them. A flag the host
/// does not define is `0`, which is never set in a received mask.
///
/// `notification` is `0` everywhere: the flag exists only through the optional
/// SCTP headers, which DREAM does not link against; it opens SCTP descriptors
/// through plain `socket(2)` and never asks for association notifications. OTP's
/// encoder likewise recognizes the name with value zero when its build lacks that
/// feature.
pub(crate) const MSG_FLAG_TABLE: &[(&str, i32)] = &[
    ("cmsg_cloexec", CMSG_CLOEXEC),
    ("confirm", CONFIRM),
    ("ctrunc", CTRUNC),
    ("dontroute", DONTROUTE),
    ("eor", EOR),
    ("errqueue", ERRQUEUE),
    ("more", MORE),
    ("nosignal", NOSIGNAL),
    ("oob", OOB),
    ("peek", PEEK),
    ("trunc", TRUNC),
    ("notification", 0),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn flag(name: &str) -> i32 {
        MSG_FLAG_TABLE
            .iter()
            .find_map(|&(n, v)| (n == name).then_some(v))
            .unwrap_or_else(|| panic!("{name} is in the table"))
    }

    /// Every Unix host the table is built for defines these, so none may be `0`: a
    /// zero would make `peek` and friends silently do nothing.
    #[cfg(unix)]
    #[test]
    fn portable_flags_carry_the_host_values() {
        assert_eq!(flag("peek"), libc::MSG_PEEK);
        assert_eq!(flag("oob"), libc::MSG_OOB);
        assert_eq!(flag("trunc"), libc::MSG_TRUNC);
        assert_eq!(flag("ctrunc"), libc::MSG_CTRUNC);
        assert_eq!(flag("dontroute"), libc::MSG_DONTROUTE);
        assert_eq!(flag("eor"), libc::MSG_EOR);
        for name in ["peek", "oob", "trunc", "ctrunc", "dontroute", "eor"] {
            assert_ne!(flag(name), 0, "{name}");
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn linux_flags_carry_the_host_values() {
        assert_eq!(flag("cmsg_cloexec"), libc::MSG_CMSG_CLOEXEC);
        assert_eq!(flag("confirm"), libc::MSG_CONFIRM);
        assert_eq!(flag("errqueue"), libc::MSG_ERRQUEUE);
        assert_eq!(flag("more"), libc::MSG_MORE);
        assert_eq!(flag("nosignal"), libc::MSG_NOSIGNAL);
        assert_eq!(flag("notification"), 0);
    }
}
