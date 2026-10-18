//! Kernel socket-option setters.

use super::*;

// ---------------------------------------------------------------------------
// Socket-option helpers via socket2
// ---------------------------------------------------------------------------
//
// `socket2::SockRef::from(fd)` borrows any `AsFd` handle (the connected
// socket's `OwnedFd`, but equally a `tokio::net::TcpListener` /
// `tokio::net::UdpSocket` reference) and gives access to the full POSIX socket
// option API without unsafe code. The helpers are generic over `AsFd` so a
// listener / UDP socket can read its live kernel options the same way a
// connected socket does -- `getopts` must report the OS-negotiated values, not
// a cached default. These are synchronous `getsockopt`/`setsockopt` syscalls
// (no `.await`), so they run directly off a borrowed fd, never via
// `Handle::block_on` (which would freeze the scheduler thread).
// (`AsFd` is imported at module scope.)

/// Apply `TCP_NODELAY` to the underlying TCP socket.
///
/// OTP: `prim_inet:setopts` option `nodelay` -> `IPPROTO_TCP / TCP_NODELAY`.
pub fn socket_set_nodelay(fd: impl AsFd, val: bool) {
    let _ = socket2::SockRef::from(&fd).set_nodelay(val);
}

/// Apply `SO_KEEPALIVE` to the underlying TCP socket.
///
/// OTP: `prim_inet:setopts` option `keepalive` -> `SOL_SOCKET / SO_KEEPALIVE`.
pub fn socket_set_keepalive(fd: impl AsFd, val: bool) {
    let _ = socket2::SockRef::from(&fd).set_keepalive(val);
}

/// Apply `SO_RCVBUF` (receive buffer size) to the underlying TCP socket.
///
/// OTP: `prim_inet:setopts` option `recbuf` -> `SOL_SOCKET / SO_RCVBUF`.
pub fn socket_set_recbuf(fd: impl AsFd, size: usize) {
    let _ = socket2::SockRef::from(&fd).set_recv_buffer_size(size);
}

/// Apply `SO_SNDBUF` (send buffer size) to the underlying TCP socket.
///
/// OTP: `prim_inet:setopts` option `sndbuf` -> `SOL_SOCKET / SO_SNDBUF`.
pub fn socket_set_sndbuf(fd: impl AsFd, size: usize) {
    let _ = socket2::SockRef::from(&fd).set_send_buffer_size(size);
}

/// Apply `SO_REUSEADDR` to the underlying socket.
///
/// OTP: `prim_inet:setopts` option `reuseaddr` maps to `?INET_OPT_REUSEADDR`,
/// which the driver maps to `SOL_SOCKET / SO_REUSEADDR`. ranch / cowboy /
/// Thousand Island all pass `{reuseaddr, true}` in their listen option lists.
///
/// On an already-bound/connected fd `SO_REUSEADDR` no longer affects the bind,
/// but the syscall still succeeds and `getsockopt` round-trips the value, which
/// matches OTP, where `setopts` on a live socket likewise just stores the flag.
pub fn socket_set_reuseaddr(fd: impl AsFd, val: bool) {
    let _ = socket2::SockRef::from(&fd).set_reuse_address(val);
}

/// Apply `IP_TOS` (IPv4 type-of-service / DSCP) to the underlying socket.
///
/// OTP: `prim_inet:setopts` option `tos` (`?INET_OPT_TOS`, type `int`),
/// which the driver maps to `IPPROTO_IP / IP_TOS`. ranch / cowboy transports
/// pass `{tos, _}`.
pub fn socket_set_tos(fd: impl AsFd, tos: u32) {
    // Linux may reset SO_PRIORITY while changing IP_TOS. OTP's inet driver
    // explicitly snapshots and restores priority around this call
    // (`setopt_prio_tos_trick` in inet_drv.c), so do the same.
    let priority = read_priority_opt(&fd);
    let _ = socket2::SockRef::from(&fd).set_tos(tos);
    if let Some(priority) = priority {
        let _ = socket_set_priority(&fd, priority);
    }
}

/// Apply `SO_PRIORITY` to the underlying classic inet socket.
///
/// `socket2` does not expose this Linux socket option. The crate already owns a
/// narrow raw-sockopt seam for classic `{raw, ...}` options, so the named
/// option uses that same audited syscall wrapper. Unlike the best-effort
/// setters above, callers propagate this result: OTP returns `{error, einval}`
/// when the host rejects a priority (for example an unprivileged value above
/// the Linux limit).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn socket_set_priority(fd: impl AsFd, priority: i32) -> std::io::Result<()> {
    crate::raw_sockopt::raw_setsockopt(
        fd,
        libc::SOL_SOCKET,
        libc::SO_PRIORITY,
        &priority.to_ne_bytes(),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn socket_set_priority(_fd: impl AsFd, _priority: i32) -> std::io::Result<()> {
    // OTP's inet driver accepts and retains the option when the platform has no
    // SO_PRIORITY definition (`inet_set_opts` skips the host call).
    Ok(())
}

/// Apply `SO_LINGER` to the underlying socket.
///
/// OTP: `prim_inet:setopts` option `linger` has type `{bool,int}`
/// (`?INET_OPT_LINGER`), which the driver maps to `SOL_SOCKET / SO_LINGER`.
/// `onoff` is the boolean; `seconds` is the linger time. ranch lists
/// `{linger, {boolean(), N}}` among its accepted transport options.
pub fn socket_set_linger(fd: impl AsFd, onoff: bool, seconds: u32) {
    let dur = if onoff {
        Some(std::time::Duration::from_secs(seconds as u64))
    } else {
        None
    };
    let _ = socket2::SockRef::from(&fd).set_linger(dur);
}

/// Write a c_int-valued `setsockopt(2)` option (companion to `read_int_opt`).
#[cfg(unix)]
pub(super) fn write_int_opt(
    fd: &impl AsFd,
    level: i32,
    optname: i32,
    val: libc::c_int,
) -> std::io::Result<()> {
    crate::raw_sockopt::raw_setsockopt(fd, level, optname, &val.to_ne_bytes())
}

// ---------------------------------------------------------------------------
// IP-level and TCP keepalive tuning setters
//
// Each follows the same best-effort pattern as the setters above: the
// `setsockopt` call is made, the result discarded. OTP's inet driver
// applies these via `inet_drv.c::inet_set_opts` -> `setsockopt(2)`;
// a failed host call stores the requested value internally but the
// descriptor is unchanged, matching the discard here.
// ---------------------------------------------------------------------------

/// Apply `SO_BROADCAST` to the underlying socket.
///
/// OTP: `prim_inet:setopts` option `broadcast` -> `SOL_SOCKET / SO_BROADCAST`.
pub fn socket_set_broadcast(fd: impl AsFd, val: bool) {
    let _ = socket2::SockRef::from(&fd).set_broadcast(val);
}

/// Apply `SO_REUSEPORT` to the underlying socket.
///
/// OTP: `prim_inet:setopts` option `reuseport` maps to `SOL_SOCKET /
/// SO_REUSEPORT`. Ranch, cowboy, and Thousand Island pass `{reuseport, true}`
/// to open SO_REUSEPORT acceptor pools.
///
/// On an already-bound/connected fd this no longer affects the current bind,
/// but the syscall still succeeds and `getsockopt` round-trips the value,
/// matching OTP, where `setopts` on a live socket likewise just stores the
/// flag. The before-bind write that actually enables port sharing happens in
/// the open path: `gen_tcp:listen/2` applies its whole option list to a
/// pre-bind `socket2` socket, and `gen_udp:open/2` uses
/// `reuseport_bound_udp_socket`.
///
/// Platforms without `SO_REUSEPORT` (Solaris/illumos/cygwin, non-Unix) have no
/// `socket2` setter; the call is a no-op there, matching the getopts side that
/// reports the option absent.
#[cfg(all(
    unix,
    not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
))]
pub fn socket_set_reuse_port(fd: impl AsFd, val: bool) {
    let _ = socket2::SockRef::from(&fd).set_reuse_port(val);
}

/// No-op `SO_REUSEPORT` setter for targets without the option.
#[cfg(not(all(
    unix,
    not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
)))]
pub fn socket_set_reuse_port(_fd: impl AsFd, _val: bool) {}

/// Create a socket inside the network namespace named by `path`.
///
/// `{netns, Path}` asks for a descriptor that belongs to another network
/// namespace, which is a property fixed at `socket(2)` time. `setns(2)` moves
/// the *calling thread*, so the whole creation runs on a short-lived scoped
/// thread: the scheduler thread is never left in a foreign namespace, not even
/// transiently, and there is no restore step an early return could skip.
///
/// The reasons match OTP's, because both reach the same two syscalls: a path
/// that names no namespace file is `enoent` from the `open(2)`, and an
/// unprivileged `setns(2)` is `eperm` -- which is what an ordinary process gets
/// on any host, since entering a network namespace needs `CAP_SYS_ADMIN`.
///
/// OTP: `inet_drv.c` `INET_LOPT_NETNS` -> `open(nsbuf)` + `setns(current_ns,
/// CLONE_NEWNET)` around the `socket(2)`.
pub fn namespace_socket(
    path: &[u8],
    domain: socket2::Domain,
    kind: socket2::Type,
    protocol: Option<socket2::Protocol>,
) -> std::io::Result<socket2::Socket> {
    use std::os::unix::ffi::OsStrExt;

    let namespace = rustix::fs::open(
        std::ffi::OsStr::from_bytes(path),
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                rustix::thread::move_into_link_name_space(
                    rustix::fd::AsFd::as_fd(&namespace),
                    Some(rustix::thread::LinkNameSpaceType::Network),
                )?;
                socket2::Socket::new(domain, kind, protocol)
            })
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("network-namespace thread panicked")))
    })
}

/// Build a UDP socket with `SO_REUSEPORT` set *before* `bind`.
///
/// The datagram analogue of what `gen_tcp:listen/2` does inline: the default
/// open path binds via `std::net::UdpSocket::bind` before applying options, so
/// `SO_REUSEPORT` must be set on a pre-bind `socket2` socket for two UDP sockets
/// to share the port as they do under OTP.
#[cfg(all(
    unix,
    not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
))]
pub fn reuseport_bound_udp_socket(addr: SocketAddr) -> std::io::Result<std::net::UdpSocket> {
    let socket = socket2::Socket::new(
        socket2::Domain::for_address(addr),
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    socket.set_reuse_port(true)?;
    socket.bind(&addr.into())?;
    Ok(socket.into())
}

/// Plain-bind fallback for targets without `SO_REUSEPORT`.
#[cfg(not(all(
    unix,
    not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
)))]
pub fn reuseport_bound_udp_socket(addr: SocketAddr) -> std::io::Result<std::net::UdpSocket> {
    std::net::UdpSocket::bind(addr)
}

/// Apply `IP_TTL` (IPv4 time-to-live) to the underlying socket.
///
/// OTP: `prim_inet:setopts` option `ttl` -> `IPPROTO_IP / IP_TTL`.
pub fn socket_set_ttl(fd: impl AsFd, ttl: u32) {
    let _ = socket2::SockRef::from(&fd).set_ttl(ttl);
}

/// Apply `IP_RECVTOS` (receive IPv4 type-of-service ancillary data).
///
/// OTP: `prim_inet:setopts` option `recvtos` -> `IPPROTO_IP / IP_RECVTOS`.
pub fn socket_set_recvtos(fd: impl AsFd, val: bool) {
    let _ = socket2::SockRef::from(&fd).set_recv_tos(val);
}

/// Apply `IPV6_RECVTCLASS` (receive IPv6 traffic-class ancillary data).
///
/// OTP: `prim_inet:setopts` option `recvtclass` -> `IPPROTO_IPV6 / IPV6_RECVTCLASS`.
pub fn socket_set_recvtclass(fd: impl AsFd, val: bool) {
    let _ = socket2::SockRef::from(&fd).set_recv_tclass_v6(val);
}

/// Apply `IPV6_V6ONLY` (restrict AF_INET6 socket to IPv6 only).
///
/// OTP: `prim_inet:setopts` option `ipv6_v6only` -> `IPPROTO_IPV6 / IPV6_V6ONLY`.
///
/// # Errors
/// Returns the original host refusal; classic SETOPTS propagates this option.
pub fn socket_set_ipv6_v6only(fd: impl AsFd, val: bool) -> std::io::Result<()> {
    socket2::SockRef::from(&fd).set_only_v6(val)
}

/// Apply `SO_DONTROUTE` (bypass normal routing, send directly to interface).
///
/// OTP: `prim_inet:setopts` option `dontroute` -> `SOL_SOCKET / SO_DONTROUTE`.
#[cfg(unix)]
pub fn socket_set_dontroute(fd: impl AsFd, val: bool) {
    let _ = write_int_opt(
        &fd,
        libc::SOL_SOCKET,
        libc::SO_DONTROUTE,
        val as libc::c_int,
    );
}

#[cfg(not(unix))]
pub fn socket_set_dontroute(_fd: impl AsFd, _val: bool) {}

/// Apply `IP_RECVTTL` (receive IPv4 TTL ancillary data).
///
/// OTP: `prim_inet:setopts` option `recvttl` -> `IPPROTO_IP / IP_RECVTTL`.
#[cfg(unix)]
pub fn socket_set_recvttl(fd: impl AsFd, val: bool) {
    let _ = write_int_opt(&fd, libc::IPPROTO_IP, libc::IP_RECVTTL, val as libc::c_int);
}

#[cfg(not(unix))]
pub fn socket_set_recvttl(_fd: impl AsFd, _val: bool) {}

/// Apply `IPV6_TCLASS` (IPv6 traffic class).
///
/// OTP: `prim_inet:setopts` option `tclass` -> `IPPROTO_IPV6 / IPV6_TCLASS`.
#[cfg(unix)]
pub fn socket_set_tclass(fd: impl AsFd, val: u32) {
    let _ = write_int_opt(
        &fd,
        libc::IPPROTO_IPV6,
        libc::IPV6_TCLASS,
        val as libc::c_int,
    );
}

#[cfg(not(unix))]
pub fn socket_set_tclass(_fd: impl AsFd, _val: u32) {}

/// Apply `TCP_KEEPIDLE` (seconds before first keepalive probe).
///
/// OTP: `prim_inet:setopts` option `keepidle` -> `IPPROTO_TCP / TCP_KEEPIDLE`.
#[cfg(unix)]
pub fn socket_set_keepidle(fd: impl AsFd, secs: u32) {
    let _ = write_int_opt(
        &fd,
        libc::IPPROTO_TCP,
        libc::TCP_KEEPIDLE,
        secs as libc::c_int,
    );
}

#[cfg(not(unix))]
pub fn socket_set_keepidle(_fd: impl AsFd, _secs: u32) {}

/// Apply `TCP_KEEPINTVL` (seconds between keepalive probes).
///
/// OTP: `prim_inet:setopts` option `keepintvl` -> `IPPROTO_TCP / TCP_KEEPINTVL`.
#[cfg(unix)]
pub fn socket_set_keepintvl(fd: impl AsFd, secs: u32) {
    let _ = write_int_opt(
        &fd,
        libc::IPPROTO_TCP,
        libc::TCP_KEEPINTVL,
        secs as libc::c_int,
    );
}

#[cfg(not(unix))]
pub fn socket_set_keepintvl(_fd: impl AsFd, _secs: u32) {}

/// Apply `TCP_KEEPCNT` (number of keepalive probes before giving up).
///
/// OTP: `prim_inet:setopts` option `keepcnt` -> `IPPROTO_TCP / TCP_KEEPCNT`.
#[cfg(unix)]
pub fn socket_set_keepcnt(fd: impl AsFd, count: u32) {
    let _ = write_int_opt(
        &fd,
        libc::IPPROTO_TCP,
        libc::TCP_KEEPCNT,
        count as libc::c_int,
    );
}

#[cfg(not(unix))]
pub fn socket_set_keepcnt(_fd: impl AsFd, _count: u32) {}

/// Apply `TCP_USER_TIMEOUT` (milliseconds before aborting a connection).
///
/// OTP: `prim_inet:setopts` option `user_timeout` -> `IPPROTO_TCP / TCP_USER_TIMEOUT`.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn socket_set_user_timeout(fd: impl AsFd, ms: u32) {
    let _ = write_int_opt(
        &fd,
        libc::IPPROTO_TCP,
        libc::TCP_USER_TIMEOUT,
        ms as libc::c_int,
    );
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn socket_set_user_timeout(_fd: impl AsFd, _ms: u32) {}

/// Apply `nopush` (TCP_CORK on Linux, TCP_NOPUSH on FreeBSD/NetBSD).
///
/// OTP: `prim_inet:setopts` option `nopush` -> `IPPROTO_TCP / INET_TCP_NOPUSH`
/// (inet_drv.c: `#if defined(TCP_CORK) ... #elif defined(TCP_NOPUSH) && !defined(__DARWIN__)`).
/// macOS (Darwin) is excluded by OTP's macro; on other platforms without either
/// constant the option is a no-op.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn socket_set_nopush(fd: impl AsFd, val: bool) {
    let _ = write_int_opt(&fd, libc::IPPROTO_TCP, libc::TCP_CORK, val as libc::c_int);
}

#[cfg(any(target_os = "freebsd", target_os = "netbsd"))]
pub fn socket_set_nopush(fd: impl AsFd, val: bool) {
    let _ = write_int_opt(&fd, libc::IPPROTO_TCP, libc::TCP_NOPUSH, val as libc::c_int);
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "netbsd",
)))]
pub fn socket_set_nopush(_fd: impl AsFd, _val: bool) {}
