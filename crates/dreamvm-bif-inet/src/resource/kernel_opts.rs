//! Kernel option snapshots and requested-kernel option reads.

use super::*;

/// Scalar family-qualified multicast interface observation.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(crate) enum MulticastInterface {
    Ipv4([u8; 4]),
    Ipv6(u32),
    Unsupported,
    Unavailable,
}

/// A one-shot read of every live kernel socket option `getopts` reports.
///
/// `getopts` cannot hold a borrowed listener / UDP fd across its per-key loop
/// (the fd lives behind an `Arc<Mutex<..>>`), so it reads the whole live set
/// once, via a single borrowed fd, with synchronous `getsockopt` syscalls,
/// and answers each requested key from this snapshot. Connected TCP sockets use
/// the same path so all three socket kinds report identical, OS-negotiated
/// values rather than a cached default.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(crate) struct KernelOptSnapshot {
    pub recbuf: Option<usize>,
    pub sndbuf: Option<usize>,
    /// `TCP_NODELAY`. `None` when the read is not applicable to this socket's
    /// family (an `AF_UNIX` descriptor answers `ENOPROTOOPT`), which OTP
    /// reports by OMITTING the name from `getopts`.
    pub nodelay: Option<bool>,
    pub keepalive: Option<bool>,
    pub reuseaddr: Option<bool>,
    pub linger: Option<(bool, u32)>,
    /// `IP_TOS`. `None` (and therefore omitted from `getopts`) when the read is
    /// not applicable, again the `AF_UNIX` case, where OTP's `inet_fill_opts`
    /// drops the name rather than reporting a value.
    pub tos: Option<u32>,
    pub priority: Option<i32>,
    // Recognised-by-OTP kernel options DREAM does not otherwise model, read live
    // so `getopts` returns the OTP value rather than `{error, einval}`. Each is
    // `None` when the kernel read is not applicable to this socket's family
    // (e.g. the IPv6-only options on an IPv4 socket): OTP OMITS such names from
    // the `getopts` result, so DREAM omits them too. Each requested name uses this scalar observation.
    pub reuseport: Option<bool>,
    pub broadcast: Option<bool>,
    pub dontroute: Option<bool>,
    pub ttl: Option<u32>,
    pub recvtos: Option<bool>,
    pub recvttl: Option<bool>,
    pub keepidle: Option<u32>,
    pub keepintvl: Option<u32>,
    pub keepcnt: Option<u32>,
    pub only_v6: Option<bool>,
    pub recvtclass: Option<bool>,
    pub tclass: Option<u32>,
    // IPv4 multicast controls. OTP's inet driver reads these through
    // `IPPROTO_IP / IP_MULTICAST_{TTL,LOOP}` for every socket regardless of type
    // or family (`inet_drv.c` `inet_fill_opts` has no family branch for these,
    // unlike `multicast_if`), so `getopts` returns the live value even on a TCP
    // or IPv6 socket, default TTL 1, loop on, rather than `{error, einval}`.
    pub multicast_if: MulticastInterface,
    pub multicast_ttl: Option<u32>,
    pub multicast_loop: Option<bool>,
}

/// Read a c_int-valued `getsockopt(2)` option, mapping a kernel error (e.g.
/// `ENOPROTOOPT` on the wrong socket family) to `None` so the caller omits the
/// name -- matching OTP's `getopts`, which drops a name the driver cannot read.
pub(super) fn read_int_opt(fd: &impl AsFd, level: i32, optname: i32) -> Option<i32> {
    let bytes = crate::raw_sockopt::raw_getsockopt(fd, level, optname, 4).ok()?;
    if bytes.len() < 4 {
        return None;
    }
    Some(i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn read_priority_opt(fd: &impl AsFd) -> Option<i32> {
    read_int_opt(fd, libc::SOL_SOCKET, libc::SO_PRIORITY)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn read_priority_opt(_fd: &impl AsFd) -> Option<i32> {
    None
}

// Private inactive candidate. Keep the complete original reader below for the
// baseline rather than measuring a mask refactor against another mask refactor.
#[cfg(feature = "getopts-requested-kernel")]
#[derive(Clone, Copy)]
enum KernelOptField {
    Recbuf,
    Sndbuf,
    Nodelay,
    Keepalive,
    Reuseaddr,
    Linger,
    Tos,
    Priority,
    Reuseport,
    Broadcast,
    Dontroute,
    Ttl,
    Recvtos,
    Recvttl,
    Keepidle,
    Keepintvl,
    Keepcnt,
    OnlyV6,
    Recvtclass,
    Tclass,
    MulticastIf,
    MulticastTtl,
    MulticastLoop,
}

#[cfg(feature = "getopts-requested-kernel")]
#[derive(Clone, Copy, Default)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(crate) struct KernelOptMask(pub(super) u32);

#[cfg(feature = "getopts-requested-kernel")]
impl KernelOptMask {
    pub(crate) fn include_name(&mut self, name: &str) {
        let field = match name {
            "recbuf" => KernelOptField::Recbuf,
            "sndbuf" => KernelOptField::Sndbuf,
            "nodelay" => KernelOptField::Nodelay,
            "keepalive" => KernelOptField::Keepalive,
            "reuseaddr" => KernelOptField::Reuseaddr,
            "linger" => KernelOptField::Linger,
            "tos" => KernelOptField::Tos,
            "priority" => KernelOptField::Priority,
            "reuseport" | "reuseport_lb" => KernelOptField::Reuseport,
            "broadcast" => KernelOptField::Broadcast,
            "dontroute" => KernelOptField::Dontroute,
            "ttl" => KernelOptField::Ttl,
            "recvtos" => KernelOptField::Recvtos,
            "recvttl" => KernelOptField::Recvttl,
            "keepidle" => KernelOptField::Keepidle,
            "keepintvl" => KernelOptField::Keepintvl,
            "keepcnt" => KernelOptField::Keepcnt,
            "ipv6_v6only" => KernelOptField::OnlyV6,
            "recvtclass" => KernelOptField::Recvtclass,
            "tclass" => KernelOptField::Tclass,
            "multicast_if" => KernelOptField::MulticastIf,
            "multicast_ttl" => KernelOptField::MulticastTtl,
            "multicast_loop" => KernelOptField::MulticastLoop,
            _ => return,
        };
        self.0 |= 1 << field as u32;
    }

    fn requests(self, field: KernelOptField) -> bool {
        self.0 & (1 << field as u32) != 0
    }

    fn read<T>(self, field: KernelOptField, read: impl FnOnce() -> Option<T>) -> Option<T> {
        if self.requests(field) { read() } else { None }
    }
}

#[cfg(feature = "getopts-requested-kernel")]
pub(crate) fn read_requested_kernel_opts(fd: impl AsFd, mask: KernelOptMask) -> KernelOptSnapshot {
    let sock = socket2::SockRef::from(&fd);
    KernelOptSnapshot {
        recbuf: mask.read(KernelOptField::Recbuf, || sock.recv_buffer_size().ok()),
        sndbuf: mask.read(KernelOptField::Sndbuf, || sock.send_buffer_size().ok()),
        nodelay: mask.read(KernelOptField::Nodelay, || sock.nodelay().ok()),
        keepalive: mask.read(KernelOptField::Keepalive, || sock.keepalive().ok()),
        reuseaddr: mask.read(KernelOptField::Reuseaddr, || sock.reuse_address().ok()),
        linger: mask.read(KernelOptField::Linger, || match sock.linger() {
            Ok(Some(dur)) => Some((true, dur.as_secs() as u32)),
            Ok(None) => Some((false, 0)),
            Err(_) => None,
        }),
        tos: mask.read(KernelOptField::Tos, || sock.tos().ok()),
        priority: mask.read(KernelOptField::Priority, || read_priority_opt(&fd)),
        reuseport: mask.read(KernelOptField::Reuseport, || sock.reuse_port().ok()),
        broadcast: mask.read(KernelOptField::Broadcast, || sock.broadcast().ok()),
        dontroute: mask.read(KernelOptField::Dontroute, || {
            read_int_opt(&fd, libc::SOL_SOCKET, libc::SO_DONTROUTE).map(|v| v != 0)
        }),
        ttl: mask.read(KernelOptField::Ttl, || sock.ttl().ok()),
        recvtos: mask.read(KernelOptField::Recvtos, || sock.recv_tos().ok()),
        recvttl: mask.read(KernelOptField::Recvttl, || {
            read_int_opt(&fd, libc::IPPROTO_IP, libc::IP_RECVTTL).map(|v| v != 0)
        }),
        keepidle: mask.read(KernelOptField::Keepidle, || {
            sock.keepalive_time().ok().map(|d| d.as_secs() as u32)
        }),
        keepintvl: mask.read(KernelOptField::Keepintvl, || {
            sock.keepalive_interval().ok().map(|d| d.as_secs() as u32)
        }),
        keepcnt: mask.read(KernelOptField::Keepcnt, || sock.keepalive_retries().ok()),
        only_v6: mask.read(KernelOptField::OnlyV6, || sock.only_v6().ok()),
        recvtclass: mask.read(KernelOptField::Recvtclass, || sock.recv_tclass_v6().ok()),
        tclass: mask.read(KernelOptField::Tclass, || {
            read_int_opt(&fd, libc::IPPROTO_IPV6, libc::IPV6_TCLASS).map(|v| v as u32)
        }),
        // OTP reads IP_MULTICAST_{TTL,LOOP} at IPPROTO_IP for any socket; on Linux
        // these succeed on TCP and IPv6 descriptors too, returning the IPv4
        // defaults (TTL 1, loop on) the inet driver reports.
        multicast_if: if mask.requests(KernelOptField::MulticastIf) {
            match sock.local_addr() {
                Ok(address) if address.is_ipv4() => {
                    match crate::raw_sockopt::raw_getsockopt(
                        &fd,
                        libc::IPPROTO_IP,
                        libc::IP_MULTICAST_IF,
                        4,
                    ) {
                        Ok(bytes) if bytes.len() == 4 => {
                            MulticastInterface::Ipv4([bytes[0], bytes[1], bytes[2], bytes[3]])
                        }
                        _ => MulticastInterface::Unavailable,
                    }
                }
                Ok(address) if address.is_ipv6() => {
                    read_int_opt(&fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_IF)
                        .map_or(MulticastInterface::Unavailable, |index| {
                            MulticastInterface::Ipv6(index as u32)
                        })
                }
                Ok(_) => MulticastInterface::Unsupported,
                Err(_) => MulticastInterface::Unavailable,
            }
        } else {
            MulticastInterface::Unavailable
        },
        multicast_ttl: mask.read(KernelOptField::MulticastTtl, || {
            read_int_opt(&fd, libc::IPPROTO_IP, libc::IP_MULTICAST_TTL).map(|v| v as u32)
        }),
        multicast_loop: mask.read(KernelOptField::MulticastLoop, || {
            read_int_opt(&fd, libc::IPPROTO_IP, libc::IP_MULTICAST_LOOP).map(|v| v != 0)
        }),
    }
}

// FDOPEN ordinals have no Rust borrow. Keep owned descriptor queries on
// their original socket2 path and use the same bounded raw kernel boundary
// only for the externally owned alternative.
pub(crate) fn read_external_kernel_opts(
    fd: crate::socket_descriptor::Nonowning,
    #[cfg(feature = "getopts-requested-kernel")] mask: KernelOptMask,
) -> KernelOptSnapshot {
    macro_rules! read {
        ($field:ident, $value:expr) => {{
            #[cfg(feature = "getopts-requested-kernel")]
            {
                mask.read(KernelOptField::$field, || $value)
            }
            #[cfg(not(feature = "getopts-requested-kernel"))]
            {
                $value
            }
        }};
    }
    let integer = |level, option| fd.read_integer_option(level, option).ok();
    let boolean = |level, option| integer(level, option).map(|value| value != 0);
    let unsigned = |level, option| integer(level, option).map(|value| value as u32);
    #[cfg(feature = "getopts-requested-kernel")]
    let multicast_requested = mask.requests(KernelOptField::MulticastIf);
    #[cfg(not(feature = "getopts-requested-kernel"))]
    let multicast_requested = true;
    let multicast_if = if multicast_requested {
        match fd.address(false) {
            Ok(address) if address.is_ipv4() => {
                let mut bytes = [0; 4];
                match crate::raw_sockopt::raw_getsockopt_into_ordinal(
                    fd.0,
                    libc::IPPROTO_IP,
                    libc::IP_MULTICAST_IF,
                    &mut bytes,
                ) {
                    Ok(4) => MulticastInterface::Ipv4(bytes),
                    _ => MulticastInterface::Unavailable,
                }
            }
            Ok(address) if address.is_ipv6() => {
                unsigned(libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_IF)
                    .map_or(MulticastInterface::Unavailable, MulticastInterface::Ipv6)
            }
            Ok(_) => MulticastInterface::Unsupported,
            Err(_) => MulticastInterface::Unavailable,
        }
    } else {
        MulticastInterface::Unavailable
    };
    KernelOptSnapshot {
        recbuf: read!(
            Recbuf,
            integer(libc::SOL_SOCKET, libc::SO_RCVBUF).map(|v| v as usize)
        ),
        sndbuf: read!(
            Sndbuf,
            integer(libc::SOL_SOCKET, libc::SO_SNDBUF).map(|v| v as usize)
        ),
        nodelay: read!(Nodelay, boolean(libc::IPPROTO_TCP, libc::TCP_NODELAY)),
        keepalive: read!(Keepalive, boolean(libc::SOL_SOCKET, libc::SO_KEEPALIVE)),
        reuseaddr: read!(Reuseaddr, boolean(libc::SOL_SOCKET, libc::SO_REUSEADDR)),
        linger: read!(
            Linger,
            crate::raw_sockopt::read_linger_ordinal(fd.0)
                .ok()
                .map(|(on, secs)| (on, secs as u32))
        ),
        tos: read!(Tos, unsigned(libc::IPPROTO_IP, libc::IP_TOS)),
        priority: read!(Priority, {
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                integer(libc::SOL_SOCKET, libc::SO_PRIORITY)
            }
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            {
                None
            }
        }),
        reuseport: read!(Reuseport, {
            #[cfg(not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin")))]
            {
                boolean(libc::SOL_SOCKET, libc::SO_REUSEPORT)
            }
            #[cfg(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))]
            {
                None
            }
        }),
        broadcast: read!(Broadcast, boolean(libc::SOL_SOCKET, libc::SO_BROADCAST)),
        dontroute: read!(Dontroute, boolean(libc::SOL_SOCKET, libc::SO_DONTROUTE)),
        ttl: read!(Ttl, unsigned(libc::IPPROTO_IP, libc::IP_TTL)),
        recvtos: read!(Recvtos, boolean(libc::IPPROTO_IP, libc::IP_RECVTOS)),
        recvttl: read!(Recvttl, boolean(libc::IPPROTO_IP, libc::IP_RECVTTL)),
        keepidle: read!(Keepidle, {
            #[cfg(target_vendor = "apple")]
            {
                unsigned(libc::IPPROTO_TCP, libc::TCP_KEEPALIVE)
            }
            #[cfg(not(target_vendor = "apple"))]
            {
                unsigned(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE)
            }
        }),
        keepintvl: read!(Keepintvl, unsigned(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL)),
        keepcnt: read!(Keepcnt, unsigned(libc::IPPROTO_TCP, libc::TCP_KEEPCNT)),
        only_v6: read!(OnlyV6, boolean(libc::IPPROTO_IPV6, libc::IPV6_V6ONLY)),
        recvtclass: read!(
            Recvtclass,
            boolean(libc::IPPROTO_IPV6, libc::IPV6_RECVTCLASS)
        ),
        tclass: read!(Tclass, unsigned(libc::IPPROTO_IPV6, libc::IPV6_TCLASS)),
        multicast_if,
        multicast_ttl: read!(
            MulticastTtl,
            unsigned(libc::IPPROTO_IP, libc::IP_MULTICAST_TTL)
        ),
        multicast_loop: read!(
            MulticastLoop,
            boolean(libc::IPPROTO_IP, libc::IP_MULTICAST_LOOP)
        ),
    }
}

/// Read the full live kernel-option set off one borrowed fd.
#[cfg(any(test, not(feature = "getopts-requested-kernel")))]
pub(crate) fn read_kernel_opts(fd: impl AsFd) -> KernelOptSnapshot {
    let sock = socket2::SockRef::from(&fd);
    KernelOptSnapshot {
        recbuf: sock.recv_buffer_size().ok(),
        sndbuf: sock.send_buffer_size().ok(),
        nodelay: sock.nodelay().ok(),
        keepalive: sock.keepalive().ok(),
        reuseaddr: sock.reuse_address().ok(),
        linger: match sock.linger() {
            Ok(Some(dur)) => Some((true, dur.as_secs() as u32)),
            Ok(None) => Some((false, 0)),
            Err(_) => None,
        },
        tos: sock.tos().ok(),
        priority: read_priority_opt(&fd),
        reuseport: sock.reuse_port().ok(),
        broadcast: sock.broadcast().ok(),
        dontroute: read_int_opt(&fd, libc::SOL_SOCKET, libc::SO_DONTROUTE).map(|v| v != 0),
        ttl: sock.ttl().ok(),
        recvtos: sock.recv_tos().ok(),
        recvttl: read_int_opt(&fd, libc::IPPROTO_IP, libc::IP_RECVTTL).map(|v| v != 0),
        keepidle: sock.keepalive_time().ok().map(|d| d.as_secs() as u32),
        keepintvl: sock.keepalive_interval().ok().map(|d| d.as_secs() as u32),
        keepcnt: sock.keepalive_retries().ok(),
        only_v6: sock.only_v6().ok(),
        recvtclass: sock.recv_tclass_v6().ok(),
        tclass: read_int_opt(&fd, libc::IPPROTO_IPV6, libc::IPV6_TCLASS).map(|v| v as u32),
        // OTP reads IP_MULTICAST_{TTL,LOOP} at IPPROTO_IP for any socket; on Linux
        // these succeed on TCP and IPv6 descriptors too, returning the IPv4
        // defaults (TTL 1, loop on) the inet driver reports.
        multicast_if: match sock.local_addr() {
            Ok(address) if address.is_ipv4() => {
                match crate::raw_sockopt::raw_getsockopt(
                    &fd,
                    libc::IPPROTO_IP,
                    libc::IP_MULTICAST_IF,
                    4,
                ) {
                    Ok(bytes) if bytes.len() == 4 => {
                        MulticastInterface::Ipv4([bytes[0], bytes[1], bytes[2], bytes[3]])
                    }
                    _ => MulticastInterface::Unavailable,
                }
            }
            Ok(address) if address.is_ipv6() => {
                read_int_opt(&fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_IF)
                    .map_or(MulticastInterface::Unavailable, |index| {
                        MulticastInterface::Ipv6(index as u32)
                    })
            }
            Ok(_) => MulticastInterface::Unsupported,
            Err(_) => MulticastInterface::Unavailable,
        },
        multicast_ttl: read_int_opt(&fd, libc::IPPROTO_IP, libc::IP_MULTICAST_TTL)
            .map(|v| v as u32),
        multicast_loop: read_int_opt(&fd, libc::IPPROTO_IP, libc::IP_MULTICAST_LOOP)
            .map(|v| v != 0),
    }
}
