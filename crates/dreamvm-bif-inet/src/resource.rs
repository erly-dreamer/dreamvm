//! TCP listener and connected-socket resources.
//!
//! Listener and socket handles are typed DREAM resources backed by per-VM
//! registries. Resource internals live behind `Arc`s so a BIF can clone the
//! state inside `Resource::with_value` and then await outside that closure.
//!
//! Connected streams use independent owned read and write halves. A passive
//! receive or active reader can therefore wait without holding the write path.
//! The active reader owns the read half while armed and observes shared packet,
//! delivery-mode, delimiter, header, and active-budget state.
//!
//! Each resource records its controlling process. Active deliveries consult
//! that owner, ownership transfer updates it, and process-exit cleanup closes
//! matching resources. Close signals the reader task, removes the registry
//! entry, and lets the final owned halves release the host descriptor.
//!
//! Endpoint addresses are immutable after connection and cached for
//! synchronous `sockname` and `peername` queries. No close or endpoint query
//! blocks a scheduler thread.

use std::net::SocketAddr;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use dreamvm_term::Pid;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::tcp::{OwnedReadHalf as TcpOwnedReadHalf, OwnedWriteHalf as TcpOwnedWriteHalf};
use tokio::net::unix::{OwnedReadHalf as UnixOwnedReadHalf, OwnedWriteHalf as UnixOwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket, UnixDatagram, UnixListener, UnixStream};
use tokio::sync::Mutex as TokioMutex;
mod framing;
mod listener;
mod reader;
mod sctp;
mod sendfile;
mod setters;
mod state;
mod stats;
mod terminal;
#[cfg(test)]
use framing::try_extract_frame;
use framing::{FrameError, try_extract_frame_limited};
pub(crate) use framing::{FrameMode, try_buffered_frame};
pub(crate) use listener::ListenerCell;
use listener::listener_closed_error;
pub use listener::{ListenerState, listener_accept, listener_close};
#[cfg(test)]
use reader::ACTIVE_FRAME_PUBLISHED;
#[cfg(test)]
use reader::drain_active_frames_locked;
#[cfg(test)]
use reader::publish_active_terminal;
pub use reader::{socket_local_addr, socket_peer_addr, spawn_socket_reader};
use sctp::unsupported_for_sctp;
pub(crate) use sctp::{SctpDescriptor, SctpPendingConnectReceipt};
pub(crate) use sendfile::{ClassicSendfileWorkerUnavailable, socket_sendfile_selected};
#[cfg(any(
    any(target_os = "linux", target_os = "android"),
    any(target_os = "freebsd", target_os = "netbsd"),
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd"
    ))
))]
pub use setters::socket_set_nopush;
pub use setters::{
    namespace_socket, socket_set_broadcast, socket_set_ipv6_v6only, socket_set_keepalive,
    socket_set_linger, socket_set_nodelay, socket_set_recbuf, socket_set_recvtclass,
    socket_set_recvtos, socket_set_reuseaddr, socket_set_sndbuf, socket_set_tos, socket_set_ttl,
};
#[cfg(any(
    all(
        unix,
        not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
    ),
    not(all(
        unix,
        not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))
    ))
))]
pub use setters::{reuseport_bound_udp_socket, socket_set_reuse_port};
#[cfg(any(unix, not(unix)))]
pub use setters::{
    socket_set_dontroute, socket_set_keepcnt, socket_set_keepidle, socket_set_keepintvl,
    socket_set_recvttl, socket_set_tclass,
};
#[cfg(any(
    any(target_os = "linux", target_os = "android"),
    not(any(target_os = "linux", target_os = "android"))
))]
pub use setters::{socket_set_priority, socket_set_user_timeout};
pub(crate) use state::active_budget_for;
pub use state::{PacketMode, SocketState, SoftOpts};
use stats::publish_output_drain;
pub(crate) use stats::{
    PreparedDeferredShutdown, PreparedOutputSubscriptions, SocketStats, socket_driver_is_connected,
    socket_shutdown_driver_invalid, socket_shutdown_driver_or_defer,
};
#[cfg(test)]
use terminal::NormalizedTerminal;
#[cfg(test)]
use terminal::normalized_terminal;
use terminal::{IoDirection, IoErrorDelivery, IoTerminal, PeerEofDelivery, TerminalReason};

// ---------------------------------------------------------------------------
// Domain-generic stream/listener/address plumbing
// ---------------------------------------------------------------------------
//
// Classic `gen_tcp` sockets carry either an IP (`AF_INET`/`AF_INET6`) or a
// Unix-domain (`AF_UNIX`, addressed with `{local, Path}`) endpoint. The socket
// state, listener cell, and cached addresses are written once against these
// small enums so the entire framing / active-mode / recv machinery drives a
// Unix stream through the same `AsyncRead`/`AsyncWrite` trait surface it uses
// for a TCP stream -- only construction and the address rendering branch.

// Ordinary Tokio streams retain their existing option descriptor. A linked
// descriptor lends its original registration instead of duplicating the fd.
pub(crate) enum SocketDescriptor {
    Owned(OwnedFd),
    Registered(Arc<tokio::io::unix::AsyncFd<socket2::Socket>>),
    External(Arc<crate::socket_descriptor::ClassicExternalSocket>),
}
impl SocketDescriptor {
    pub(crate) fn owned_fd(&self) -> Option<BorrowedFd<'_>> {
        match self {
            Self::Owned(fd) => Some(fd.as_fd()),
            Self::Registered(io) => Some(io.get_ref().as_fd()),
            Self::External(_) => None,
        }
    }

    pub(crate) fn shutdown(&self, how: std::net::Shutdown) -> std::io::Result<()> {
        match self {
            Self::External(io) => io.descriptor().shutdown(how),
            _ => socket2::SockRef::from(&self.owned_fd().expect("owned descriptor variant"))
                .shutdown(how),
        }
    }

    fn shutdown_terminal(&self, how: std::net::Shutdown) -> std::io::Result<()> {
        match self {
            Self::External(_) => Ok(()),
            _ => self.shutdown(how),
        }
    }

    pub(crate) fn apply_option(
        &self,
        option: &crate::tcp::ConnectKernelOpt,
    ) -> std::io::Result<()> {
        match self {
            Self::External(io) => option.apply_external(io.descriptor()),
            _ => option.apply(self.owned_fd().expect("owned descriptor variant")),
        }
    }

    pub(crate) fn raw_getopt_buffer(
        &self,
        level: i32,
        name: i32,
        bytes: Vec<u8>,
    ) -> std::io::Result<Vec<u8>> {
        crate::raw_sockopt::raw_getsockopt_buffer_ordinal(self.as_raw_fd(), level, name, bytes)
    }

    #[cfg(any(test, not(feature = "getopts-requested-kernel")))]
    pub(crate) fn kernel_opts(&self) -> KernelOptSnapshot {
        match self {
            Self::External(io) => read_external_kernel_opts(
                io.descriptor(),
                #[cfg(feature = "getopts-requested-kernel")]
                KernelOptMask(u32::MAX),
            ),
            _ => read_kernel_opts(self.owned_fd().expect("owned descriptor variant")),
        }
    }

    #[cfg(feature = "getopts-requested-kernel")]
    pub(crate) fn requested_kernel_opts(&self, mask: KernelOptMask) -> KernelOptSnapshot {
        match self {
            Self::External(io) => read_external_kernel_opts(io.descriptor(), mask),
            _ => {
                read_requested_kernel_opts(self.owned_fd().expect("owned descriptor variant"), mask)
            }
        }
    }
}
impl std::os::fd::AsRawFd for SocketDescriptor {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        match self {
            Self::Owned(fd) => fd.as_raw_fd(),
            Self::Registered(io) => io.get_ref().as_raw_fd(),
            Self::External(io) => io.as_raw_fd(),
        }
    }
}

/// Re-poll a read or write that failed with a transient errno.
///
/// `inet_drv.c` never reports `EAGAIN`/`EWOULDBLOCK` to the socket owner: the
/// input callback answers 0 and stays armed, send and accept do the same, and
/// send also loops on `EINTR` (`tcp_inet_input`, `tcp_sendv`, `tcp_inet_ctl`
/// accept). A read or write here that surfaces either must therefore retry
/// (`Interrupted`) or re-arm (`WouldBlock`) rather than become a
/// `{tcp_error, S, Reason}` or `{error, Reason}`.
fn poll_retrying_transient<T>(
    cx: &mut Context<'_>,
    mut attempt: impl FnMut(&mut Context<'_>) -> Poll<std::io::Result<T>>,
) -> Poll<std::io::Result<T>> {
    loop {
        match attempt(cx) {
            Poll::Ready(Err(error)) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Poll::Ready(Err(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            other => return other,
        }
    }
}

/// A connected classic-socket read half. Delegates `AsyncRead` to the concrete
/// TCP or Unix half so the framing and active-mode reader code is unaware of the
/// address family.
pub(crate) enum OwnedReadHalf {
    Tcp(TcpOwnedReadHalf),
    Unix(UnixOwnedReadHalf),
    Registered(Arc<tokio::io::unix::AsyncFd<socket2::Socket>>),
    External(Arc<crate::socket_descriptor::ClassicExternalSocket>),
}

impl AsyncRead for OwnedReadHalf {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        poll_retrying_transient(cx, |cx| match this {
            OwnedReadHalf::Tcp(s) => Pin::new(&mut *s).poll_read(cx, buf),
            OwnedReadHalf::Unix(s) => Pin::new(&mut *s).poll_read(cx, buf),
            OwnedReadHalf::External(socket) => {
                let length = std::task::ready!(socket.poll_read(cx, buf.initialize_unfilled()))?;
                buf.advance(length);
                Poll::Ready(Ok(()))
            }
            OwnedReadHalf::Registered(_) if buf.remaining() == 0 => Poll::Ready(Ok(())),
            OwnedReadHalf::Registered(socket) => loop {
                let mut ready = std::task::ready!(socket.poll_read_ready(cx))?;
                match ready.try_io(|socket| {
                    std::io::Read::read(&mut socket.get_ref(), buf.initialize_unfilled())
                }) {
                    Ok(Ok(length)) => {
                        buf.advance(length);
                        return Poll::Ready(Ok(()));
                    }
                    Ok(Err(error)) => return Poll::Ready(Err(error)),
                    Err(_) => continue,
                }
            },
        })
    }
}

/// The concrete write half behind [`OwnedWriteHalf`].
enum WriteHalfKind {
    External(Arc<crate::socket_descriptor::ClassicExternalSocket>),
    Tcp(TcpOwnedWriteHalf),
    Unix(UnixOwnedWriteHalf),
    Registered(
        Arc<tokio::io::unix::AsyncFd<socket2::Socket>>,
        Arc<std::sync::atomic::AtomicBool>,
    ),
}

impl WriteHalfKind {
    /// Release the half without Tokio's implicit `shutdown(SHUT_WR)`.
    fn forget(self) {
        match self {
            WriteHalfKind::Tcp(s) => s.forget(),
            WriteHalfKind::Unix(s) => s.forget(),
            WriteHalfKind::Registered(s, _) => drop(s),
            WriteHalfKind::External(s) => drop(s),
        }
    }
}

/// A connected classic-socket write half that preserves abortive close.
///
/// Tokio's owned write half calls `shutdown(SHUT_WR)` when dropped. OTP closes
/// the descriptor directly, so an active `SO_LINGER {true, 0}` produces a TCP
/// reset rather than first sending a graceful FIN. Suppress the implicit
/// half-close only for that abortive setting; ordinary closes keep Tokio's
/// graceful behavior.
pub(crate) struct OwnedWriteHalf(Option<WriteHalfKind>);

impl OwnedWriteHalf {
    fn tcp(half: TcpOwnedWriteHalf) -> Self {
        Self(Some(WriteHalfKind::Tcp(half)))
    }

    fn unix(half: UnixOwnedWriteHalf) -> Self {
        Self(Some(WriteHalfKind::Unix(half)))
    }
}

impl OwnedWriteHalf {
    /// Write without waiting. Variants without a non-blocking write report
    /// `WouldBlock`, which sends the caller down the waiting path.
    fn try_write(&self, buf: &[u8]) -> std::io::Result<usize> {
        match self.0.as_ref() {
            Some(WriteHalfKind::Tcp(s)) => s.try_write(buf),
            Some(WriteHalfKind::Unix(s)) => s.try_write(buf),
            _ => Err(std::io::ErrorKind::WouldBlock.into()),
        }
    }
}

impl Drop for OwnedWriteHalf {
    fn drop(&mut self) {
        let Some(kind) = self.0.take() else {
            return;
        };
        let linger = match &kind {
            WriteHalfKind::External(_) => return,
            WriteHalfKind::Tcp(s) => socket2::SockRef::from(s.as_ref()).linger(),
            WriteHalfKind::Unix(s) => socket2::SockRef::from(s.as_ref()).linger(),
            WriteHalfKind::Registered(s, _) => socket2::SockRef::from(s.get_ref()).linger(),
        };
        let abortive = linger
            .ok()
            .flatten()
            .is_some_and(|duration| duration.is_zero());
        if abortive {
            kind.forget();
        } else if let WriteHalfKind::Registered(socket, closed) = kind {
            if !closed.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }
            // Only the original owner close may shut down a registered
            // descriptor. Dropping an unpublished backing leaves it intact.
            let _ = socket.get_ref().shutdown(std::net::Shutdown::Write);
        }
    }
}

fn write_half_gone() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is closed")
}

impl AsyncWrite for OwnedWriteHalf {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        poll_retrying_transient(cx, |cx| match this.0.as_mut() {
            Some(WriteHalfKind::Tcp(s)) => Pin::new(&mut *s).poll_write(cx, buf),
            Some(WriteHalfKind::Unix(s)) => Pin::new(&mut *s).poll_write(cx, buf),
            Some(WriteHalfKind::External(s)) => s.poll_write(cx, buf),
            Some(WriteHalfKind::Registered(socket, _)) => loop {
                let mut ready = std::task::ready!(socket.poll_write_ready(cx))?;
                match ready.try_io(|socket| std::io::Write::write(&mut socket.get_ref(), buf)) {
                    Ok(result) => return Poll::Ready(result),
                    Err(_) => continue,
                }
            },
            None => Poll::Ready(Err(write_half_gone())),
        })
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut().0.as_mut() {
            Some(WriteHalfKind::Tcp(s)) => Pin::new(s).poll_flush(cx),
            Some(WriteHalfKind::Unix(s)) => Pin::new(s).poll_flush(cx),
            Some(WriteHalfKind::Registered(_, _) | WriteHalfKind::External(_)) => {
                Poll::Ready(Ok(()))
            }
            None => Poll::Ready(Err(write_half_gone())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut().0.as_mut() {
            Some(WriteHalfKind::External(s)) => {
                Poll::Ready(s.descriptor().shutdown(std::net::Shutdown::Write))
            }
            Some(WriteHalfKind::Tcp(s)) => Pin::new(s).poll_shutdown(cx),
            Some(WriteHalfKind::Unix(s)) => Pin::new(s).poll_shutdown(cx),
            Some(WriteHalfKind::Registered(socket, _)) => {
                Poll::Ready(socket.get_ref().shutdown(std::net::Shutdown::Write))
            }
            None => Poll::Ready(Err(write_half_gone())),
        }
    }
}

/// A freshly connected or accepted classic stream, before it is split into
/// halves and wrapped in a [`SocketState`].
pub(crate) enum AcceptedStream {
    External(Arc<crate::socket_descriptor::ClassicExternalSocket>),
    Tcp(TcpStream),
    Unix(UnixStream),
    Registered(Arc<tokio::io::unix::AsyncFd<socket2::Socket>>),
}

impl AcceptedStream {
    pub(crate) fn apply_priority(&self, priority: i32) -> std::io::Result<()> {
        match self {
            Self::External(io) => {
                crate::tcp::ConnectKernelOpt::Priority(priority).apply_external(io.descriptor())
            }
            _ => socket_set_priority(self.owned_fd().expect("owned stream variant"), priority),
        }
    }

    fn owned_fd(&self) -> Option<BorrowedFd<'_>> {
        match self {
            Self::Tcp(s) => Some(s.as_fd()),
            Self::Unix(s) => Some(s.as_fd()),
            Self::Registered(s) => Some(s.get_ref().as_fd()),
            Self::External(_) => None,
        }
    }
}

/// The cached local/peer address of a classic socket or listener, in the shape
/// OTP's `inet:sockname`/`peername` return: an IP `{Addr, Port}` for the inet
/// families, or a `{local, Path}` for a Unix-domain socket (an empty path is the
/// unnamed autobind end).
#[derive(Clone, Debug)]
pub(crate) enum Endpoint {
    Inet(SocketAddr),
    /// AF_UNIX path bytes; empty means unnamed (the autobind end).
    Unix(Vec<u8>),
}

impl Endpoint {
    /// The port for tracing/log fields. A Unix endpoint has no port, so it
    /// reports `0` (used only in structured-log fields, never on the wire).
    pub(crate) fn port(&self) -> u16 {
        match self {
            Endpoint::Inet(sa) => sa.port(),
            Endpoint::Unix(_) => 0,
        }
    }
}

/// Extract the address bytes from a Unix `SocketAddr` in OTP's `{local, Path}`
/// shape.
///
/// Three cases, all of which OTP's `inet_get_address` renders as a plain
/// `{local, Binary}`:
///
/// - a filesystem pathname, reported as its bytes;
/// - a Linux *abstract* name, reported with its leading NUL retained -- the
///   whole point of the abstract namespace is that the first `sun_path` byte is
///   `\0` and the rest is an opaque name with no filesystem entry;
/// - an unnamed (never-bound, or autobind) socket, reported as `<<>>`, which is
///   what OTP answers for the connecting end of a Unix-domain stream.
pub(crate) fn unix_addr_path(addr: &tokio::net::unix::SocketAddr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    if let Some(name) = addr.as_abstract_name() {
        let mut path = Vec::with_capacity(name.len() + 1);
        path.push(0);
        path.extend_from_slice(name);
        return path;
    }
    match addr.as_pathname() {
        Some(p) => p.as_os_str().as_bytes().to_vec(),
        None => Vec::new(),
    }
}

pub(crate) fn socket2_endpoint(address: socket2::SockAddr) -> Option<Endpoint> {
    if let Some(address) = address.as_socket() {
        return Some(Endpoint::Inet(address));
    }
    if !address.is_unix() {
        return None;
    }
    use std::os::unix::ffi::OsStrExt;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Some(name) = address.as_abstract_namespace() {
        let mut bytes = Vec::with_capacity(name.len() + 1);
        bytes.push(0);
        bytes.extend_from_slice(name);
        return Some(Endpoint::Unix(bytes));
    }
    Some(Endpoint::Unix(
        address
            .as_pathname()
            .map(|path| path.as_os_str().as_bytes().to_vec())
            .unwrap_or_default(),
    ))
}

/// Build the kernel `sockaddr_un` for an address of the shape OTP's driver
/// protocol carries, with no length policy of its own.
///
/// `std`'s path-based Unix APIs go through `Path`, which refuses the interior
/// NUL that names a Linux abstract address, so every Unix-domain entry point
/// builds its address here instead. An empty path is the unnamed address; a
/// leading NUL selects the abstract namespace and the remaining bytes are the
/// name; anything else is a filesystem pathname.
pub(crate) fn unix_sockaddr(path: &[u8]) -> std::io::Result<rustix::net::SocketAddrUnix> {
    if path.is_empty() {
        return Ok(rustix::net::SocketAddrUnix::new_unnamed());
    }
    if path[0] == 0 {
        return rustix::net::SocketAddrUnix::new_abstract_name(&path[1..]).map_err(Into::into);
    }
    rustix::net::SocketAddrUnix::new(path).map_err(Into::into)
}

/// `sizeof(struct sockaddr_un.sun_path)`, the bound `inet_drv.c` measures a
/// classic `{local, Path}` address against.
const SUN_PATH_BYTES: usize = 108;

/// Build the `sockaddr_un` for a *classic* (`gen_tcp` / `gen_udp` / `inet`)
/// `{local, Path}` address, applying the driver's own length rule first.
///
/// `inet_drv.c:inet_set_address`' `AF_UNIX` arm refuses the address with
/// `EINVAL` before any syscall when it would not fit `sun_path`, and it counts
/// the NUL terminator only for a filesystem pathname: a Linux abstract address
/// already starts with `\0` and needs no terminator, so it may use the full
/// 108 bytes while a pathname is capped at 107. Reproducing the check here
/// keeps the reason `einval` rather than whatever errno the kernel or the
/// address builder would otherwise pick (`ENAMETOOLONG`), which is what OTP
/// 29.0.5 answers for both an over-long pathname and an over-long abstract
/// name.
pub(crate) fn classic_unix_sockaddr(path: &[u8]) -> std::io::Result<rustix::net::SocketAddrUnix> {
    let terminator = usize::from(path.first().is_some_and(|&byte| byte != 0));
    if path.len() + terminator > SUN_PATH_BYTES {
        return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
    }
    unix_sockaddr(path)
}

/// Create an `AF_UNIX` socket of `kind` bound to `path` (unbound when `path` is
/// empty), non-blocking and ready to hand to `from_std`.
///
/// Binding is skipped entirely for the unnamed address rather than issuing a
/// `bind(2)` with a zero-length `sun_path`: on Linux that would *autobind* the
/// socket to a kernel-chosen abstract name, which `inet:sockname` would then
/// report instead of OTP's `{local, <<>>}`.
pub(crate) fn bound_unix_socket(
    path: &[u8],
    kind: socket2::Type,
) -> std::io::Result<socket2::Socket> {
    let address = classic_unix_sockaddr(path)?;
    let socket = socket2::Socket::new(socket2::Domain::UNIX, kind, None)?;
    if !path.is_empty() {
        rustix::net::bind(&socket, &address)?;
    }
    socket.set_nonblocking(true)?;
    Ok(socket)
}

/// A live listen socket, keyed by address family.
#[derive(Clone)]
pub(crate) enum ListenerKind {
    External(Arc<crate::socket_descriptor::ClassicExternalSocket>),
    Tcp(Arc<TcpListener>),
    Registered(Arc<tokio::io::unix::AsyncFd<socket2::Socket>>),
    Unix(Arc<UnixListener>),
}

impl ListenerKind {
    pub(crate) fn owned_fd(&self) -> Option<BorrowedFd<'_>> {
        match self {
            Self::External(_) => None,
            Self::Tcp(l) => Some(l.as_fd()),
            Self::Registered(l) => Some(l.get_ref().as_fd()),
            Self::Unix(l) => Some(l.as_fd()),
        }
    }
    pub(crate) fn local_addr(&self) -> std::io::Result<socket2::SockAddr> {
        match self {
            Self::External(io) => io.descriptor().address(false),
            _ => socket2::SockRef::from(&self.owned_fd().expect("owned listener variant"))
                .local_addr(),
        }
    }
    pub(crate) fn apply_option(
        &self,
        option: &crate::tcp::ConnectKernelOpt,
    ) -> std::io::Result<()> {
        match self {
            Self::External(io) => option.apply_external(io.descriptor()),
            _ => option.apply(self.owned_fd().expect("owned listener variant")),
        }
    }
    #[cfg(any(test, not(feature = "getopts-requested-kernel")))]
    fn kernel_opts(&self) -> KernelOptSnapshot {
        match self {
            Self::External(io) => read_external_kernel_opts(
                io.descriptor(),
                #[cfg(feature = "getopts-requested-kernel")]
                KernelOptMask(u32::MAX),
            ),
            _ => read_kernel_opts(self.owned_fd().expect("owned listener variant")),
        }
    }
    #[cfg(feature = "getopts-requested-kernel")]
    fn requested_kernel_opts(&self, mask: KernelOptMask) -> KernelOptSnapshot {
        match self {
            Self::External(io) => read_external_kernel_opts(io.descriptor(), mask),
            _ => read_requested_kernel_opts(self.owned_fd().expect("owned listener variant"), mask),
        }
    }
}
impl AsRawFd for ListenerKind {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        match self {
            Self::External(io) => io.as_raw_fd(),
            _ => self.owned_fd().expect("owned listener variant").as_raw_fd(),
        }
    }
}

/// A live datagram socket, keyed by address family.
///
/// The datagram sibling of [`ListenerKind`] / [`AcceptedStream`]: `gen_udp`
/// addresses either an IP peer (`AF_INET`/`AF_INET6`) or a Unix-domain peer
/// (`AF_UNIX` `SOCK_DGRAM`, addressed with `{local, Path}`). The whole
/// `gen_udp` machinery -- passive `recv`, the active-mode reader task, the
/// soft-option store, the wire counters -- is written against this enum and the
/// [`Endpoint`] it reports, so only socket construction, the peer-address
/// rendering, and the inet-only kernel options differ per domain.
///
/// OTP routes the two families through separate backend modules
/// (`inet_udp` vs `local_udp`, selected by `inet:udp_module/1`) onto the *same*
/// `inet_drv` descriptor; DREAM keeps the same single-registry shape.
pub(crate) enum DatagramSocket {
    External(Arc<crate::socket_descriptor::ClassicExternalSocket>),
    Inet(UdpSocket),
    Registered(Arc<tokio::io::unix::AsyncFd<socket2::Socket>>),
    Unix(UnixDatagram),
    /// A classic `gen_sctp` descriptor.
    ///
    /// SCTP is message-oriented like UDP, so it shares the datagram registry,
    /// the soft-option store, the wire counters, and the owner-exit sweep. It
    /// does not share the *wire* path: an SCTP message carries per-association
    /// control data and may be a notification rather than data, which needs
    /// `sendmsg(2)` / `recvmsg(2)` directly (see `crate::sctp_sys`). Tokio has
    /// no type for a `SOCK_SEQPACKET` SCTP socket, so readiness comes from an
    /// `AsyncFd` over the `socket2` descriptor, as the modern `socket` host
    /// does for its non-stream descriptors.
    Sctp(SctpDescriptor),
}

impl std::os::fd::AsRawFd for DatagramSocket {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        match self {
            Self::External(io) => io.as_raw_fd(),
            _ => self.owned_fd().expect("owned datagram variant").as_raw_fd(),
        }
    }
}

impl DatagramSocket {
    pub(crate) fn owned_fd(&self) -> Option<BorrowedFd<'_>> {
        match self {
            Self::External(_) => None,
            Self::Inet(s) => Some(s.as_fd()),
            Self::Registered(s) => Some(s.get_ref().as_fd()),
            Self::Unix(s) => Some(s.as_fd()),
            Self::Sctp(s) => Some(s.socket().as_fd()),
        }
    }
    pub(crate) fn apply_option(
        &self,
        option: &crate::tcp::ConnectKernelOpt,
    ) -> std::io::Result<()> {
        match self {
            Self::External(io) => option.apply_external(io.descriptor()),
            _ => option.apply(self.owned_fd().expect("owned datagram variant")),
        }
    }
    pub(crate) fn raw_getopt_buffer(
        &self,
        level: i32,
        name: i32,
        bytes: Vec<u8>,
    ) -> std::io::Result<Vec<u8>> {
        crate::raw_sockopt::raw_getsockopt_buffer_ordinal(self.as_raw_fd(), level, name, bytes)
    }
    #[cfg(any(test, not(feature = "getopts-requested-kernel")))]
    pub(crate) fn kernel_opts(&self) -> KernelOptSnapshot {
        match self {
            Self::External(io) => read_external_kernel_opts(
                io.descriptor(),
                #[cfg(feature = "getopts-requested-kernel")]
                KernelOptMask(u32::MAX),
            ),
            _ => read_kernel_opts(self.owned_fd().expect("owned datagram variant")),
        }
    }
    #[cfg(feature = "getopts-requested-kernel")]
    pub(crate) fn requested_kernel_opts(&self, mask: KernelOptMask) -> KernelOptSnapshot {
        match self {
            Self::External(io) => read_external_kernel_opts(io.descriptor(), mask),
            _ => read_requested_kernel_opts(self.owned_fd().expect("owned datagram variant"), mask),
        }
    }

    pub(crate) fn is_inet(&self) -> bool {
        match self {
            Self::External(io) => io
                .descriptor()
                .address(false)
                .is_ok_and(|address| address.as_socket().is_some()),
            Self::Inet(_) => true,
            Self::Registered(io) => io
                .get_ref()
                .local_addr()
                .is_ok_and(|address| address.as_socket().is_some()),
            Self::Unix(_) | Self::Sctp(_) => false,
        }
    }

    pub(crate) async fn async_io<T>(
        &self,
        interest: tokio::io::Interest,
        mut operation: impl FnMut() -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        match self {
            Self::External(io) => io.async_io(interest, operation).await,
            Self::Inet(io) => io.async_io(interest, operation).await,
            Self::Unix(io) => io.async_io(interest, operation).await,
            Self::Registered(io) => io.async_io(interest, |_| operation()).await,
            Self::Sctp(_) => Err(unsupported_for_sctp()),
        }
    }

    /// One non-blocking send on the connected peer. OTP's inet driver never
    /// parks a datagram send: a full send buffer answers `{error, eagain}`
    /// (`packet_inet_command`), so there is no writability wait to outlive a
    /// close or a killed caller. `EINTR` is reported too, as OTP's UDP branch
    /// replies with the errno unretried.
    pub(crate) fn send(&self, bytes: &[u8]) -> std::io::Result<usize> {
        if matches!(self, Self::Sctp(_)) {
            return Err(unsupported_for_sctp());
        }
        nix::sys::socket::send(self.as_raw_fd(), bytes, nix::sys::socket::MsgFlags::empty())
            .map_err(std::io::Error::from)
    }

    /// The bound local address, in `inet:sockname` shape. `None` when the
    /// kernel read fails.
    pub(crate) fn local_endpoint(&self) -> Option<Endpoint> {
        match self {
            DatagramSocket::External(s) => s
                .descriptor()
                .address(false)
                .ok()
                .and_then(socket2_endpoint),
            DatagramSocket::Inet(s) => s.local_addr().ok().map(Endpoint::Inet),
            DatagramSocket::Registered(s) => {
                s.get_ref().local_addr().ok().and_then(socket2_endpoint)
            }
            DatagramSocket::Unix(s) => s
                .local_addr()
                .ok()
                .map(|a| Endpoint::Unix(unix_addr_path(&a))),
            DatagramSocket::Sctp(s) => s
                .socket()
                .local_addr()
                .ok()
                .and_then(|a| a.as_socket())
                .map(Endpoint::Inet),
        }
    }

    /// The connected peer address, or `None` when the socket has no peer
    /// (`getpeername` -> `ENOTCONN`).
    pub(crate) fn peer_endpoint(&self) -> Option<Endpoint> {
        match self {
            DatagramSocket::External(s) => {
                s.descriptor().address(true).ok().and_then(socket2_endpoint)
            }
            DatagramSocket::Inet(s) => s.peer_addr().ok().map(Endpoint::Inet),
            DatagramSocket::Registered(s) => {
                s.get_ref().peer_addr().ok().and_then(socket2_endpoint)
            }
            DatagramSocket::Unix(s) => s
                .peer_addr()
                .ok()
                .map(|a| Endpoint::Unix(unix_addr_path(&a))),
            DatagramSocket::Sctp(s) => s
                .socket()
                .peer_addr()
                .ok()
                .and_then(|a| a.as_socket())
                .map(Endpoint::Inet),
        }
    }

    /// Receive one datagram on a *connected* socket, discarding the (fixed)
    /// source address.
    pub(crate) async fn recv(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            DatagramSocket::External(s) => {
                s.async_io(tokio::io::Interest::READABLE, || {
                    nix::sys::socket::recv(s.as_raw_fd(), buf, nix::sys::socket::MsgFlags::empty())
                        .map_err(std::io::Error::from)
                })
                .await
            }
            DatagramSocket::Inet(s) => s.recv(buf).await,
            DatagramSocket::Registered(s) => {
                s.async_io(tokio::io::Interest::READABLE, |socket| {
                    nix::sys::socket::recv(
                        socket.as_raw_fd(),
                        buf,
                        nix::sys::socket::MsgFlags::empty(),
                    )
                    .map_err(std::io::Error::from)
                })
                .await
            }
            DatagramSocket::Unix(s) => s.recv(buf).await,
            // `gen_sctp` never takes the shared datagram receive path: an SCTP
            // message needs `recvmsg(2)` for its control data and notification
            // flag. Reaching here means a `gen_udp` entry point was handed an
            // SCTP socket, which the kernel would refuse just as loudly.
            DatagramSocket::Sctp(_) => Err(unsupported_for_sctp()),
        }
    }

    /// Receive one datagram and report its sender as an [`Endpoint`].
    pub(crate) async fn recv_from(&self, buf: &mut [u8]) -> std::io::Result<(usize, Endpoint)> {
        match self {
            DatagramSocket::External(s) => {
                s.async_io(tokio::io::Interest::READABLE, || {
                    recv_datagram_ordinal(s.as_raw_fd(), buf)
                })
                .await
            }
            DatagramSocket::Registered(s) => {
                s.async_io(tokio::io::Interest::READABLE, |socket| {
                    recv_datagram_ordinal(socket.as_raw_fd(), buf)
                })
                .await
            }
            DatagramSocket::Inet(s) => {
                let (n, peer) = s.recv_from(buf).await?;
                Ok((n, Endpoint::Inet(peer)))
            }
            DatagramSocket::Unix(s) => {
                let (n, peer) = s.recv_from(buf).await?;
                Ok((n, Endpoint::Unix(unix_addr_path(&peer))))
            }
            DatagramSocket::Sctp(_) => Err(unsupported_for_sctp()),
        }
    }

    /// Send one datagram to `dest` with a single non-blocking attempt (see
    /// [`DatagramSocket::send`]; `EINTR` is reported, as OTP does for UDP). A family mismatch between the socket and
    /// the destination is `EAFNOSUPPORT`, exactly as the kernel reports for a
    /// `sendto(2)` with the wrong `sockaddr` family.
    pub(crate) fn send_to(&self, data: &[u8], dest: &Endpoint) -> std::io::Result<usize> {
        match (self, dest) {
            (DatagramSocket::External(s), endpoint) => {
                let address = match endpoint {
                    Endpoint::Inet(address) => socket2::SockAddr::from(*address),
                    Endpoint::Unix(path) => crate::raw_sockopt::sendto_local_address(path)
                        .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EINVAL))?,
                };
                crate::raw_sockopt::sendto_ordinal(s.as_raw_fd(), data, 0, &address)
            }
            // The syscalls bypass Tokio's readiness cache on purpose: a
            // cleared writable edge would otherwise answer `eagain` for a
            // socket the kernel would accept.
            (DatagramSocket::Inet(s), Endpoint::Inet(addr)) => {
                rustix::net::sendto(s, data, rustix::net::SendFlags::empty(), addr)
                    .map_err(std::io::Error::from)
            }
            (DatagramSocket::Registered(s), Endpoint::Inet(addr)) => {
                let address = socket2::SockAddr::from(*addr);
                s.get_ref().send_to(data, &address)
            }
            (DatagramSocket::Registered(s), Endpoint::Unix(path)) => {
                let address = classic_unix_sockaddr(path)?;
                rustix::net::sendto(s.get_ref(), data, rustix::net::SendFlags::empty(), &address)
                    .map_err(std::io::Error::from)
            }
            // Not `UnixDatagram::send_to`: its destination goes through `Path`,
            // which cannot express a Linux abstract address.
            (DatagramSocket::Unix(s), Endpoint::Unix(path)) => {
                let address = classic_unix_sockaddr(path)?;
                rustix::net::sendto(s, data, rustix::net::SendFlags::empty(), &address)
                    .map_err(std::io::Error::from)
            }
            (DatagramSocket::Sctp(_), _) => Err(unsupported_for_sctp()),
            _ => Err(std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT)),
        }
    }

    /// Fix the socket's default peer (`connect(2)` on a datagram socket sets an
    /// address filter; there is no handshake).
    pub(crate) async fn connect(&self, dest: &Endpoint) -> std::io::Result<()> {
        match (self, dest) {
            (DatagramSocket::External(s), endpoint) => {
                let address = match endpoint {
                    Endpoint::Inet(address) => socket2::SockAddr::from(*address),
                    Endpoint::Unix(path) => crate::raw_sockopt::sendto_local_address(path)
                        .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EINVAL))?,
                };
                s.descriptor().connect(&address)
            }

            (DatagramSocket::Inet(s), Endpoint::Inet(addr)) => s.connect(*addr).await,
            (DatagramSocket::Registered(s), Endpoint::Inet(addr)) => {
                s.get_ref().connect(&(*addr).into())
            }
            (DatagramSocket::Registered(s), Endpoint::Unix(path)) => {
                rustix::net::connect(s.get_ref(), &classic_unix_sockaddr(path)?).map_err(Into::into)
            }
            // `connect(2)` on a datagram socket only records the default peer,
            // so this stays synchronous; it goes through the shared address
            // builder so an abstract peer is expressible.
            (DatagramSocket::Unix(s), Endpoint::Unix(path)) => {
                let address = classic_unix_sockaddr(path)?;
                rustix::net::connect(s, &address).map_err(Into::into)
            }
            (DatagramSocket::Sctp(_), _) => Err(unsupported_for_sctp()),
            _ => Err(std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT)),
        }
    }
}

/// The error a `gen_udp` data-path call gets when handed an SCTP descriptor.
fn recv_datagram_ordinal(fd: i32, buf: &mut [u8]) -> std::io::Result<(usize, Endpoint)> {
    use nix::sys::socket::{SockaddrStorage, recvfrom};
    let (length, address) = recvfrom::<SockaddrStorage>(fd, buf).map_err(std::io::Error::from)?;
    let address = match address {
        Some(address) => address,
        None if crate::socket_descriptor::Nonowning(fd)
            .address(false)
            .is_ok_and(|address| address.is_unix()) =>
        {
            return Ok((length, Endpoint::Unix(Vec::new())));
        }
        None => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "datagram omitted sender",
            ));
        }
    };
    let endpoint = if let Some(address) = address.as_sockaddr_in() {
        Endpoint::Inet(std::net::SocketAddr::from(*address))
    } else if let Some(address) = address.as_sockaddr_in6() {
        Endpoint::Inet(std::net::SocketAddr::from(*address))
    } else if let Some(address) = address.as_unix_addr() {
        use std::os::unix::ffi::OsStrExt;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(name) = address.as_abstract() {
            let mut bytes = Vec::with_capacity(name.len() + 1);
            bytes.push(0);
            bytes.extend_from_slice(name);
            return Ok((length, Endpoint::Unix(bytes)));
        }
        Endpoint::Unix(
            address
                .path()
                .map(|path| path.as_os_str().as_bytes().to_vec())
                .unwrap_or_default(),
        )
    } else {
        return Err(std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT));
    };
    Ok((length, endpoint))
}

/// Internal mutable state for a connected TCP socket.
///
/// The stream is split into an independent read half and write half so that a
/// `recv` in flight does not block a concurrent `send` (and vice versa). Each
/// half lives behind its own `Mutex` and is reached through its own `Arc`, so
/// the read and write paths share no lock: a blocking `recv` holds only the
/// read-half mutex, leaving the write-half mutex free for a concurrent `send`.
///
/// The read half uses a `tokio::sync::Mutex` because `socket_recv` awaits on
/// it (`recv` is genuinely async). The write half likewise uses a tokio mutex
/// for `socket_send`.
///
/// Addresses (`peer_addr`, `local_addr`) are cached at construction because
/// they are immutable for a connected socket's lifetime.
#[derive(Clone)]
pub(crate) struct SocketInner {
    pub(crate) passive_receive: crate::passive_receive::PassiveReceiveSlot,
    /// Serialize a complete synchronous SETOPTS callback with active framing.
    /// The callback may arm the reader before later encoded options apply.
    /// No guard crosses an await; framing takes this before its option/buffer locks.
    pub(crate) option_callback: Arc<std::sync::Mutex<()>>,
    allocation_context: Option<dreamvm_alloc::AccountingContext>,
    port_activity: Option<dreamvm_resources::port_profile::PortActivitySource>,
    pub(crate) read_half: Arc<TokioMutex<Option<OwnedReadHalf>>>,
    /// Signals a passive receive when the active reader returns ownership of
    /// the read half after `{active, once | N}` exhausts its delivery credit.
    ///
    /// The `Option` in [`Self::read_half`] is the durable ownership state. A
    /// waiter arms this notification before inspecting that state, so a
    /// handoff cannot be lost even though `notify_waiters` stores no permit.
    /// The active reader parks rather than exiting and takes the same half back
    /// on reactivation, which preserves one reader task per socket.
    pub(crate) read_handoff: Arc<tokio::sync::Notify>,
    pub(crate) write_half: Arc<TokioMutex<Option<OwnedWriteHalf>>>,
    /// Signals every waiter on this socket that it has been closed. Notified by
    /// `socket_close` so a `close/1` issued while the active-mode reader is
    /// parked in `read().await` (no inbound data, no EOF) does not deadlock,
    /// and so a passive `gen_tcp:recv/2,3` parked on the same descriptor ends
    /// with `{error, closed}` the way OTP's does.
    ///
    /// `notify_waiters`, not `notify_one`: a close is a state transition every
    /// waiter must observe, and there can be more than one -- the active reader
    /// and a passive receive are different tasks on one descriptor. A
    /// single-waiter wakeup leaves the others parked forever.
    pub(crate) shutdown: Arc<tokio::sync::Notify>,
    /// Durable "this socket has been closed" state, paired with [`Self::shutdown`].
    ///
    /// A broadcast notification stores no permit for a waiter that arrives
    /// after it fires, so the flag carries the same fact for anyone who was not
    /// yet registered. `socket_close` sets it BEFORE notifying, and every
    /// waiter arms its `Notified` before reading it, so a close landing in the
    /// gap between the two is caught by one of them rather than missed by both.
    ///
    /// The listener cells encode this state as an emptied cell instead; a
    /// connected socket cannot, because its halves live behind async mutexes a
    /// synchronous `gen_tcp:close/1` must not take.
    pub(crate) closed: Arc<std::sync::atomic::AtomicBool>,
    /// Set (before [`Self::closed`]) when the close drops queued output: a
    /// `send_timeout_close` expiry or an abortive `{linger, {true, 0}}` close.
    /// A committed write blocked on a silent peer ends on seeing both flags;
    /// an ordinary close lets it finish, as OTP flushes the queue first.
    pub(crate) discard_output: Arc<std::sync::atomic::AtomicBool>,
    /// Dup of the underlying TCP socket fd, captured before `into_split`.
    /// Used by `inet:setopts/2` and `inet:getopts/2` to apply and read kernel
    /// socket options synchronously via `socket2::SockRef` without needing to
    /// lock the async read/write mutexes.
    pub(crate) socket_fd: Arc<SocketDescriptor>,
    /// Remote peer address, cached at connect/accept time.
    ///
    /// `getpeername` on a connected socket returns the same value for its
    /// lifetime; caching at construction avoids any mutex on the hot path.
    /// OTP's `prim_inet:peername` calls `getpeername` per-call, but the
    /// result is identical and this cache is observationally equivalent.
    pub(crate) peer_addr: Option<Endpoint>,
    /// Local address, cached at connect/accept time. Same rationale as
    /// `peer_addr`.
    pub(crate) local_addr: Option<Endpoint>,
    /// Half-close policy: whether reaching EOF on the read side also closes the
    /// write side.
    ///
    /// `true` (the default, matching OTP's `exitf = 1`): on peer-FIN (EOF),
    /// close the full socket -- `tcp_closed` is delivered and the write half is
    /// dropped. `false` (OTP `{exit_on_close, false}`): on peer-FIN, drop only
    /// the read half via `desc_close_read`; the write half stays open so the
    /// caller can still send until it calls `gen_tcp:close/1`.
    ///
    /// Stored inside `SocketInner` (rather than as a plain bool in
    /// `SocketState`) because `spawn_socket_reader` and `socket_recv` receive
    /// only a `SocketInner` clone and need to consult it at EOF time.
    ///
    /// OTP: `inet_descriptor.exitf` in
    /// `erts/emulator/drivers/common/inet_drv.c:1240`; set by
    /// `INET_LOPT_EXITONCLOSE` in `inet_set_opts` (line 7009); consulted in
    /// `tcp_recv_closed` (line 12713) and `tcp_recv_error` (line 12761).
    pub(crate) exit_on_close: Arc<std::sync::atomic::AtomicI32>,
    /// Serializes the decide-register-arm sequence of `{active, _}` setopts,
    /// which any process holding the socket may run from any scheduler.
    pub(crate) active_transition: Arc<std::sync::Mutex<()>>,
    /// Whether a connection reset is reported as `econnreset` or as a close.
    ///
    /// OTP's inet driver defaults this option to false and applies the gate to
    /// active and passive reads as well as sends.
    pub(crate) show_econnreset: Arc<std::sync::atomic::AtomicBool>,
    /// Directional terminal I/O state for the classic inet descriptor.
    ///
    /// OTP closes a descriptor exactly once when a reset is discovered, then
    /// retains one delayed result for the opposite passive operation. Keeping
    /// that transition behind one short-held mutex makes a concurrent reader
    /// and writer agree on which operation discovered the reset and prevents a
    /// duplicate active error/close publication.
    io_terminal: Arc<std::sync::Mutex<IoTerminal>>,
    /// Leftover bytes carried between passive-mode `recv` calls under a framed
    /// `{packet, _}` mode. A single kernel read can deliver more than one frame
    /// (or a partial frame); framed `recv` parses one complete frame from this
    /// buffer and retains the remainder for the next call. Empty (and unused)
    /// in raw mode, where each `recv` returns whatever the kernel hands over.
    ///
    /// OTP: the inet driver's per-descriptor `i_buf`/`i_ptr` accumulation
    /// (`erts/emulator/drivers/common/inet_drv.c`), consulted by
    /// `tcp_remain`/`tcp_deliver` to split framed packets.
    pub(crate) recv_buf: Arc<TokioMutex<Vec<u8>>>,
    /// HTTP parse state for `{packet, http | http_bin}` mode: `0` => expect a
    /// start-line (request/status line), `1` => expect a header line. Mirrors
    /// OTP's per-descriptor `statep` consulted by `packet_parse_http`
    /// (`erts/emulator/beam/packet_parser.c`). Reset to `0` at end-of-headers.
    ///
    /// Carried as an `Arc<AtomicU8>` inside `SocketInner` (rather than a field
    /// on `SocketState`) because `socket_recv_http` drives the parse from a
    /// `SocketInner` clone outside the `Resource::with_value` boundary and must
    /// read-modify-write the state across recv calls.
    pub(crate) http_state: Arc<std::sync::atomic::AtomicU8>,
    /// Live `{packet, _}` framing mode for the active-mode reader task.
    ///
    /// The reader task (`spawn_socket_reader`) frames each delivered packet the
    /// same way passive `recv` does, so active and passive return byte-identical
    /// payloads. A socket can switch packet modes mid-stream (`setopts({packet,
    /// _})`), so the reader must consult the *current* mode per frame rather than
    /// a snapshot taken at arm time. The authoritative copy is
    /// `SocketState::soft_opts.packet` (behind a `std::sync::Mutex`); this is the
    /// shared mirror the reader reads, kept in lock-step by `setopts` (which
    /// writes both). It lives in `SocketInner` (not `SocketState`) for the same
    /// reason as `recv_buf`/`http_state`: the reader only holds a `SocketInner`
    /// clone, taken outside the `Resource::with_value` boundary.
    pub(crate) packet_mode: Arc<std::sync::Mutex<PacketMode>>,
    /// Live `{mode, binary | list}` flag for the active-mode reader task.
    ///
    /// `true` == binary (the default). When a socket is in `list` mode the
    /// active-mode reader must deliver the payload of `{tcp, S, Data}` (and the
    /// `line`/length framings) as an Erlang *string* (list of byte integers),
    /// not a binary -- exactly like a passive `recv` in list mode. OTP `ssh`
    /// relies on this: its version-exchange handler reads the hello banner under
    /// `{packet, line}` in the default (list) mode and matches `"SSH-" ++ _`
    /// (`ssh_connection_handler.erl:1154`); a binary payload never matches that
    /// list pattern, so the banner is misclassified as an info-line and the
    /// handshake fails with "Protocol mismatch".
    ///
    /// Mirror of `SocketState::soft_opts.binary_mode`, kept in lock-step by
    /// `setopts` for the same reason as `packet_mode`: the reader holds only a
    /// `SocketInner` clone and cannot reach `SocketState`. `http`/`http_bin`
    /// payloads are tuples and unaffected by this flag.
    pub(crate) binary_mode: Arc<std::sync::atomic::AtomicI32>,
    /// Mirror of `SocketState::soft_opts.header` (`{header, N}`), kept in
    /// lock-step by `setopts` for the same reason as `binary_mode`: the active-
    /// mode reader holds only a `SocketInner` clone. Consulted (with
    /// `binary_mode`) by `drain_active_frames` to split the leading `N` bytes of
    /// each binary-mode payload into a list prefix. `http`/`http_bin` payloads
    /// are tuples and unaffected.
    pub(crate) header: Arc<std::sync::atomic::AtomicU32>,
    /// Live `{deliver, term | port}` selector for the active reader.
    ///
    /// `true` keeps the transport-tagged term shape; `false` sends the raw
    /// de-framed bytes through the classic `{Socket,{data,Payload}}` port
    /// protocol. Kept in lock-step with [`SoftOpts::deliver_term`].
    pub(crate) deliver_term: Arc<std::sync::atomic::AtomicI32>,
    /// Live `{line_delimiter, Byte}` for the active-mode reader task and the
    /// passive `socket_recv_framed` path.
    ///
    /// Mirror of `SoftOpts::line_delimiter`, kept in lock-step by
    /// `SocketState::update_soft_opts` for the same reason as `binary_mode`
    /// and `header`: the reader task holds only a `SocketInner` clone and
    /// cannot reach `SocketState`. Default `\n` (0x0a), matching
    /// `SoftOpts::default().line_delimiter`.
    pub(crate) line_delimiter: Arc<std::sync::atomic::AtomicU8>,
    /// Live `{packet_size, N}` receive limit. `0` means unlimited.
    ///
    /// The framing paths inspect this before waiting for a declared packet
    /// body, so an oversized length header fails immediately with `emsgsize`
    /// instead of growing `recv_buf` toward an attacker-controlled length.
    /// Kept in lock-step with `SoftOpts::packet_size` by
    /// [`SocketState::update_soft_opts`].
    pub(crate) packet_size: Arc<std::sync::atomic::AtomicU32>,
    /// Live byte / packet counters backing `inet:getstat/1,2`.
    ///
    /// Lives on `SocketInner` (not `SocketState`) because both the passive
    /// `recv`/`send` BIFs and the off-thread active-mode reader hold only a
    /// `SocketInner` clone; the counters must be reachable from every delivery
    /// path. OTP keeps the equivalent counters per descriptor
    /// (`erts/emulator/drivers/common/inet_drv.c`: `recv_oct`, `recv_cnt`,
    /// `recv_max`, `send_oct`, `send_cnt`, `send_max`).
    pub(crate) stats: Arc<SocketStats>,
    /// Remaining active-mode framing budget for the reader task: how many more
    /// packets it may frame-and-deliver before it must hold the rest of the
    /// stream *raw* in `recv_buf`.
    ///
    /// `-1` == unlimited (`{active, true}`); `0` == passive/exhausted (buffer
    /// raw, deliver nothing); `N > 0` == `N` packets left (`{active, once}` == 1,
    /// `{active, N}` == N). Set on every arm (from the [`ActiveMode`]) by
    /// `setopts`/`connect`; decremented by [`drain_active_frames`] per delivered
    /// packet.
    ///
    /// # Why the reader must be budget-aware (OTP parity)
    ///
    /// OTP's inet driver frames *lazily* at delivery: `{active, once}` frames
    /// exactly one packet, delivers it, reverts to passive, and holds the
    /// remaining bytes RAW in its accumulation buffer -- so a later
    /// `setopts({packet, _} | {mode, _})` re-frames that remainder under the
    /// *then-current* options (`inet_drv.c` `tcp_deliver`). DREAM's reader
    /// instead frames eagerly on read; without this budget it would greedily
    /// extract *every* complete frame the read buffer happens to contain and
    /// queue them pre-framed, so a mid-stream option change could never re-frame
    /// them. That mis-frames the ssh handshake: the client coalesces its version
    /// line and its first (binary) KEXINIT into one TCP segment; the server reads
    /// the version line under `{packet, line}` list mode, and the KEXINIT bytes
    /// -- which contain a `\n` -- were being chopped into a bogus list "line"
    /// instead of being held raw and re-framed as a binary packet after the
    /// `setopts({packet,0},{mode,binary})` that follows the version exchange
    /// (`ssh_connection_handler.erl:660`). Budget-gating holds that remainder raw.
    pub(crate) active_budget: Arc<std::sync::atomic::AtomicI64>,
    /// Poked by an active-mode arm (`setopts`/`connect`) so the reader re-drains
    /// the raw remainder already sitting in `recv_buf` under the *current* packet
    /// / mode options, without waiting for fresh socket bytes.
    ///
    /// Required because, after `{active, once}` holds a remainder raw and the
    /// owner re-arms with changed options, no new bytes may arrive (the ssh
    /// server has the client's KEXINIT buffered and the client is now waiting on
    /// the server) -- so the re-frame must be triggered proactively. The reader
    /// races this against its `read()` in the same `select!` as `shutdown`.
    pub(crate) rearm: Arc<tokio::sync::Notify>,
}

/// Send bytes via a cloned `SocketInner` arc.
///
/// Locks only the write half, so a concurrent `socket_recv` (which locks the
/// read half) is not blocked.
///
/// OTP: `gen_tcp:send/2`.
// Exact ordinary writer admission. This owns only scalar accounting and
// shares the already canonical SocketStats; it adds no output queue.
struct PendingSocketSend {
    stats: Arc<SocketStats>,
    remaining: u64,
}
impl PendingSocketSend {
    fn admit(stats: Arc<SocketStats>, bytes: usize) -> Result<Self, std::io::Error> {
        let bytes =
            u64::try_from(bytes).map_err(|_| std::io::Error::other("send backlog overflow"))?;
        let mut history = stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stats
            .pending_send
            .fetch_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |pending| pending.checked_add(bytes),
            )
            .map_err(|_| std::io::Error::other("send backlog overflow"))?;
        // inet_output_count precedes the queue/write attempt, including framed
        // header bytes and accepted zero-length output.
        stats.record_send_locked(&mut history, bytes as usize);
        drop(history);
        Ok(Self {
            stats,
            remaining: bytes,
        })
    }
    fn written(&mut self, bytes: usize) {
        let bytes = bytes as u64;
        assert!(
            bytes <= self.remaining,
            "one write drains only its admitted buffer"
        );
        let mut history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.remaining -= bytes;
        let previous = self
            .stats
            .pending_send
            .fetch_sub(bytes, std::sync::atomic::Ordering::SeqCst);
        let notices = if previous == bytes {
            (
                history.deferred_shutdown.take(),
                history.empty_out_first.take(),
                history.empty_out_batches.take(),
            )
        } else {
            (None, None, None)
        };
        drop(history);
        publish_output_drain(notices.0, notices.1, notices.2);
    }
}
impl Drop for PendingSocketSend {
    fn drop(&mut self) {
        let mut history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let remaining = self.remaining;
        let previous = self
            .stats
            .pending_send
            .fetch_sub(remaining, std::sync::atomic::Ordering::SeqCst);
        self.remaining = 0;
        let notices = if previous == remaining {
            (
                history.deferred_shutdown.take(),
                history.empty_out_first.take(),
                history.empty_out_batches.take(),
            )
        } else {
            (None, None, None)
        };
        drop(history);
        publish_output_drain(notices.0, notices.1, notices.2);
    }
}

/// Construct the same FIFO write operation without publishing output effects.
/// On its first poll after host-trap admission, output accounting and scalar
/// backlog are admitted before the writer lock wait. Cancellation retires only
/// the remaining bytes; each successful host write drains them once.
#[cfg(test)]
pub fn socket_send(
    inner: &SocketInner,
    data: Vec<u8>,
) -> impl std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static + use<> {
    socket_send_command(inner, data, None)
}

/// Accept one listener send callback after host-trap admission.
/// A valid listening driver accepts the byte vector before replying enotconn.
/// Construction or cancellation before first poll has no accounting effect.
pub(crate) fn listener_send_port_command(
    listener: &ListenerState,
    command_bytes: usize,
) -> impl std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static + use<> {
    let inner = listener.clone_inner();
    let source = listener.classic_activity().cloned();
    async move {
        if inner.kind().is_none() {
            return Err(listener_closed_error());
        }
        if let Some(source) = source {
            source.record_driver_output(command_bytes);
        }
        Err(std::io::Error::from_raw_os_error(libc::ENOTCONN))
    }
}

/// Send one selected TCP command with its original, unframed byte envelope.
/// Accounting commits on first admitted poll, before any host write result.
pub(crate) fn socket_send_port_command(
    inner: &SocketInner,
    data: Vec<u8>,
    command_bytes: usize,
) -> impl std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static + use<> {
    socket_send_command(inner, data, Some(command_bytes))
}

fn socket_send_command(
    inner: &SocketInner,
    data: Vec<u8>,
    command_bytes: Option<usize>,
) -> impl std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static + use<> {
    let inner = inner.clone();
    let policy = dreamvm_resources::native_trap::DetachPolicy::at_admission();
    async move {
        // Host trap admission completes before this future can be polled.
        // Admit output once, before waiting for the existing writer lock.
        inner.preflight_io(IoDirection::Write)?;
        let mut pending = PendingSocketSend::admit(Arc::clone(&inner.stats), data.len())?;
        if let (Some(source), Some(bytes)) = (inner.port_activity.as_ref(), command_bytes) {
            source.record_driver_output(bytes);
        }
        // A close ends the wait for the writer lock. It also ends the caller's
        // wait for the write itself, but not the write: see `write_committed`.
        let wh = tokio::select! {
            wh = Arc::clone(&inner.write_half).lock_owned() => wh,
            () = socket_closed_signal(&inner) => return Err(socket_closed_error()),
        };
        inner.preflight_io(IoDirection::Write)?;
        let Some(half) = wh.as_ref() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "socket is closed",
            ));
        };
        // Most sends fit the kernel buffer: finish them here with no task.
        let mut written = 0;
        while written < data.len() {
            match half.try_write(&data[written..]) {
                Ok(0) => return Err(write_zero(&inner)),
                Ok(bytes) => {
                    written += bytes;
                    pending.written(bytes);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(write_failed(&inner, error)),
            }
        }
        if written == data.len() {
            return Ok(());
        }
        // The kernel buffer is full and some or none of the bytes went out.
        // Like OTP's driver queue the remainder outlives a sender that dies,
        // so it runs on its own task (see `DetachPolicy`); a close ends only
        // this caller's wait for it.
        let task = policy.start(write_committed(inner.clone(), wh, data, written, pending));
        tokio::select! {
            result = task => result.unwrap_or_else(|| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "send task ended",
                ))
            }),
            () = socket_closed_signal(&inner) => Err(socket_closed_error()),
        }
    }
}

fn write_zero(inner: &SocketInner) -> std::io::Error {
    write_failed(
        inner,
        std::io::Error::new(std::io::ErrorKind::WriteZero, "socket write returned zero"),
    )
}

fn write_failed(inner: &SocketInner, error: std::io::Error) -> std::io::Error {
    inner
        .finish_io_error(IoDirection::Write, error, IoErrorDelivery::PassiveCurrent)
        .0
}

/// Finish an accepted send once the kernel buffer filled, holding the writer.
///
/// Ends early only when a close has asked for queued output to be dropped, in
/// which case the write half is released so the peer sees the close. An
/// ordinary close lets it finish, as OTP flushes the queue first.
async fn write_committed(
    inner: SocketInner,
    mut wh: tokio::sync::OwnedMutexGuard<Option<OwnedWriteHalf>>,
    data: Vec<u8>,
    mut written: usize,
    mut pending: PendingSocketSend,
) -> Result<(), std::io::Error> {
    use tokio::io::AsyncWriteExt;
    let Some(s) = wh.as_mut() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "socket is closed",
        ));
    };
    while written < data.len() {
        let step = tokio::select! {
            result = s.write(&data[written..]) => Some(result),
            () = output_discarded(&inner) => None,
        };
        match step {
            None => {
                wh.take();
                return Err(socket_closed_error());
            }
            Some(Ok(0)) => return Err(write_zero(&inner)),
            Some(Ok(bytes)) => {
                written += bytes;
                pending.written(bytes);
            }
            Some(Err(error)) => return Err(write_failed(&inner, error)),
        }
    }
    Ok(())
}

// tcp_reply_data tests deliver=port before its passive async-term branch.
// Count only the completed body, never incomplete reads or length prefixes.
fn record_passive_port_body(inner: &SocketInner, bytes: usize) {
    if inner
        .deliver_term
        .load(std::sync::atomic::Ordering::Relaxed)
        == 0
        && !inner.closed.load(std::sync::atomic::Ordering::Acquire)
        && let Some(source) = inner.port_activity.as_ref()
    {
        source.record_driver_input(bytes);
    }
}

/// Receive bytes via a cloned `SocketInner` arc.
///
/// - `length == 0`: block until at least one byte (or EOF) arrives, then drain
///   everything already buffered without waiting on a fresh network read. A
///   single `read()` returns only as much as the kernel hands over in one call,
///   which can be a partial slice of what the peer already sent; OTP's
///   raw-mode `recv(S, 0)` returns all currently-available data. The
///   zero-duration-timeout drain loop mirrors the ssl crate's
///   `tls_socket_recv`: ready bytes are appended, a pending read ends the drain
///   without blocking on the network.
/// - `length > 0`: read exactly `length` bytes ([`socket_recv_exact`]).
///
/// Locks only the read half, so a concurrent `socket_send` is not blocked.
/// Only called in passive mode. An exhausted active reader task may still be
/// parked while returning ownership of the read half; this path waits for that
/// handoff instead of treating the temporary `None` as a closed descriptor.
///
/// OTP: `gen_tcp:recv/2,3`.
pub async fn socket_recv(inner: &SocketInner, length: usize) -> Result<Vec<u8>, std::io::Error> {
    use tokio::io::AsyncReadExt;
    if length > 0 {
        return socket_recv_exact(inner, length).await;
    }
    let mut rh = passive_read_half(inner).await?;
    // Bytes an earlier receive left buffered (an exact receive that timed out
    // part-way, or a raw remainder from a framed mode) precede anything the
    // kernel holds, as in OTP's `tcp_recv` with an input buffer. The read
    // half is held, so no reader can add to the buffer meanwhile.
    {
        let mut buffered = inner.recv_buf.lock().await;
        if !buffered.is_empty() {
            let out = std::mem::take(&mut *buffered);
            inner.stats.record_recv(out.len());
            record_passive_port_body(inner, out.len());
            return Ok(out);
        }
    }
    match &mut *rh {
        Some(s) => {
            {
                // First read blocks until at least one byte (or EOF) arrives.
                let mut out = vec![0u8; 4096];
                let n = match s.read(&mut out).await {
                    Ok(n) => n,
                    Err(error) => {
                        return Err(inner
                            .finish_io_error(
                                IoDirection::Read,
                                error,
                                IoErrorDelivery::PassiveCurrent,
                            )
                            .0);
                    }
                };
                if n == 0 {
                    return Err(inner.finish_peer_eof(PeerEofDelivery::PassiveCurrent));
                }
                out.truncate(n);

                // Drain any further bytes already sitting in the socket buffer.
                // A zero-duration timeout polls the read once: ready bytes are
                // appended, a pending read (nothing more buffered) ends the
                // drain without waiting on the network.
                let mut chunk = vec![0u8; 4096];
                loop {
                    match tokio::time::timeout(std::time::Duration::ZERO, s.read(&mut chunk)).await
                    {
                        Ok(Ok(0)) => {
                            inner.finish_peer_eof(PeerEofDelivery::PassiveAfterData);
                            break;
                        }
                        Ok(Ok(m)) => out.extend_from_slice(&chunk[..m]),
                        Ok(Err(error)) => {
                            return Err(inner
                                .finish_io_error(
                                    IoDirection::Read,
                                    error,
                                    IoErrorDelivery::PassiveCurrent,
                                )
                                .0);
                        }
                        Err(_elapsed) => break,
                    }
                }
                inner.stats.record_recv(out.len());
                record_passive_port_body(inner, out.len());
                Ok(out)
            }
        }
        None => Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "socket is closed",
        )),
    }
}

/// Read exactly `length` bytes, holding partial progress in `recv_buf`.
///
/// A receive timeout or a killed caller drops this future mid-read. Bytes
/// already taken from the kernel stay in `recv_buf` for the next receive, as
/// they stay in OTP's driver input buffer (`tcp_recv_timeout` only resets
/// `i_remain`). The read half is taken before `recv_buf`, as in every passive
/// receive, so an active reader draining into the buffer never finds it locked.
async fn socket_recv_exact(inner: &SocketInner, length: usize) -> Result<Vec<u8>, std::io::Error> {
    use tokio::io::AsyncReadExt;
    let mut rh = passive_read_half(inner).await?;
    let mut pending = inner.recv_buf.lock().await;
    let Some(s) = &mut *rh else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "socket is closed",
        ));
    };
    let mut chunk = vec![0u8; length.saturating_sub(pending.len()).min(64 * 1024)];
    while pending.len() < length {
        let want = (length - pending.len()).min(chunk.len());
        match s.read(&mut chunk[..want]).await {
            Ok(0) => return Err(inner.finish_peer_eof(PeerEofDelivery::PassiveCurrent)),
            Ok(n) => pending.extend_from_slice(&chunk[..n]),
            Err(error) => {
                return Err(inner
                    .finish_io_error(IoDirection::Read, error, IoErrorDelivery::PassiveCurrent)
                    .0);
            }
        }
    }
    let buf: Vec<u8> = pending.drain(..length).collect();
    inner.stats.record_recv(buf.len());
    record_passive_port_body(inner, buf.len());
    Ok(buf)
}

/// Lock the read half for a passive receive, waiting out active-reader
/// ownership after `{active, once | N}` exhausts its credit.
///
/// Both notifications are armed before the durable state checks. The
/// asynchronous read-half mutex is released before either wait, and the
/// terminal mutex is held only inside synchronous `preflight_io` calls.
async fn passive_read_half(
    inner: &SocketInner,
) -> Result<tokio::sync::MutexGuard<'_, Option<OwnedReadHalf>>, std::io::Error> {
    loop {
        let handed_off = inner.read_handoff.notified();
        tokio::pin!(handed_off);
        handed_off.as_mut().enable();
        let terminal = inner.shutdown.notified();
        tokio::pin!(terminal);
        terminal.as_mut().enable();

        let guard = inner.read_half.lock().await;
        inner.preflight_io(IoDirection::Read)?;
        if guard.is_some() {
            return Ok(guard);
        }
        drop(guard);

        // A terminal transition or close can land after the locked check but
        // before the select. Recheck the durable state after releasing the
        // async mutex; the armed notifications cover everything after it.
        inner.preflight_io(IoDirection::Read)?;
        if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(socket_closed_error());
        }

        tokio::select! {
            biased;
            () = &mut terminal => {},
            () = &mut handed_off => {},
        }
    }
}

/// Receive one framed packet under a `{packet, line | 1 | 2 | 4}` mode.
///
/// Resolves one complete frame from the per-socket leftover buffer
/// ([`SocketInner::recv_buf`]), reading more bytes from the socket only when the
/// buffer does not yet hold a full frame. Leftover bytes past the frame are
/// retained for the next call.
///
/// EOF semantics match OTP's framed driver path: a partial (incomplete) frame
/// left in the buffer when the peer closes is **discarded** and the call returns
/// `UnexpectedEof` (surfaced as `{error, closed}`), unlike raw mode which would
/// hand back the trailing partial bytes.
///
/// OTP: `tcp_remain`/`tcp_deliver` (`erts/emulator/drivers/common/inet_drv.c`)
/// and `gen_tcp:recv/2,3` with a non-raw `{packet, _}`.
pub async fn socket_recv_framed(
    inner: &SocketInner,
    mode: FrameMode,
) -> Result<Vec<u8>, std::io::Error> {
    use tokio::io::AsyncReadExt;
    // Read the current line delimiter. Must be done before the lock guard is
    // held across awaits (atomic load is sync and instant).
    let delim = inner
        .line_delimiter
        .load(std::sync::atomic::Ordering::Relaxed);

    // Fast path: a complete frame is already buffered from a prior read. The
    // buffer lock is released before waiting for the read half; see below.
    {
        let mut leftover = inner.recv_buf.lock().await;
        inner.preflight_io(IoDirection::Read)?;
        let packet_size = inner.packet_size.load(std::sync::atomic::Ordering::Relaxed);
        match try_extract_frame_limited(&mut leftover, &mode, delim, packet_size) {
            Ok(Some(frame)) => {
                record_passive_port_body(inner, frame.len());
                return Ok(frame);
            }
            Ok(None) => {}
            Err(FrameError::PacketTooLarge) => {
                leftover.clear();
                drop(leftover);
                return Err(finish_oversized_passive_read(inner).await);
            }
        }
    }

    // Take the read half BEFORE the buffer: while this call waits for the half
    // an active reader may own it, and a reader draining into a buffer this
    // call held would find the lock taken. The half held, no reader runs.
    let mut rh = passive_read_half(inner).await?;
    let mut leftover = inner.recv_buf.lock().await;
    let s = rh
        .as_mut()
        .expect("passive read-half handoff returned without ownership");

    let mut chunk = vec![0u8; 4096];
    loop {
        let packet_size = inner.packet_size.load(std::sync::atomic::Ordering::Relaxed);
        match try_extract_frame_limited(&mut leftover, &mode, delim, packet_size) {
            Ok(Some(frame)) => {
                record_passive_port_body(inner, frame.len());
                return Ok(frame);
            }
            Ok(None) => {}
            Err(FrameError::PacketTooLarge) => {
                leftover.clear();
                let error = inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
                *rh = None;
                if inner
                    .exit_on_close
                    .load(std::sync::atomic::Ordering::Relaxed)
                    != 0
                {
                    let _ = inner.write_half.lock().await.take();
                }
                return Err(error);
            }
        }
        let n = match s.read(&mut chunk).await {
            Ok(n) => n,
            Err(error) => {
                return Err(inner
                    .finish_io_error(IoDirection::Read, error, IoErrorDelivery::PassiveCurrent)
                    .0);
            }
        };
        if n == 0 {
            // Peer closed. A partial frame is discarded (OTP returns {error,
            // closed} rather than the trailing bytes).
            leftover.clear();
            return Err(inner.finish_peer_eof(PeerEofDelivery::PassiveCurrent));
        }
        inner.stats.record_recv(n);
        leftover.extend_from_slice(&chunk[..n]);
    }
}

/// Close the read side after an oversized or malformed frame was found while
/// no read half is held, and return the `emsgsize` error for the caller.
async fn finish_oversized_passive_read(inner: &SocketInner) -> std::io::Error {
    let error = inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
    let mut rh = inner.read_half.lock().await;
    *rh = None;
    drop(rh);
    if inner
        .exit_on_close
        .load(std::sync::atomic::Ordering::Relaxed)
        != 0
    {
        let _ = inner.write_half.lock().await.take();
    }
    error
}

fn packet_too_large_error() -> std::io::Error {
    #[cfg(unix)]
    return std::io::Error::from_raw_os_error(libc::EMSGSIZE);

    #[cfg(not(unix))]
    std::io::Error::new(std::io::ErrorKind::InvalidData, "packet too large")
}

/// Receive and parse one HTTP line under `{packet, http | http_bin}`.
///
/// Reads one line from the per-socket leftover buffer (refilling from the
/// socket as needed), then parses it with [`crate::http_parser::parse_line`]
/// against the per-socket HTTP state ([`SocketInner::http_state`]). The state
/// advances start-line -> header and resets to start-line at end-of-headers,
/// mirroring OTP's `statep`. On a malformed line the parser yields an
/// `HttpParsed::Error` (the `{http_error, Line}` shape) -- this is a normal
/// successful `recv` result, NOT an `Err`.
///
/// EOF with no complete line buffered returns `UnexpectedEof` (=> `{error,
/// closed}`), matching the framed-recv EOF contract.
///
/// OTP: `packet_parse_http` (`erts/emulator/beam/packet_parser.c`) driven by
/// `tcp_deliver` for a `{packet, http*}` descriptor.
pub(crate) async fn socket_recv_http(
    inner: &SocketInner,
) -> Result<crate::http_parser::HttpParsed, std::io::Error> {
    use crate::http_parser::{HttpState, parse_line};
    use std::sync::atomic::Ordering;
    use tokio::io::AsyncReadExt;

    // HTTP always splits on '\n' regardless of the socket's line_delimiter.
    let http = FrameMode::Http { binary: false };

    // Fast path: a complete line is already buffered. The buffer lock is
    // released before waiting for the read half; see `socket_recv_framed`.
    let buffered = {
        let mut leftover = inner.recv_buf.lock().await;
        inner.preflight_io(IoDirection::Read)?;
        let packet_size = inner.packet_size.load(Ordering::Relaxed);
        match try_extract_frame_limited(&mut leftover, &http, b'\n', packet_size) {
            Ok(line) => line,
            Err(FrameError::PacketTooLarge) => {
                leftover.clear();
                drop(leftover);
                return Err(finish_oversized_passive_read(inner).await);
            }
        }
    };
    let line = match buffered {
        Some(line) => line,
        None => {
            let mut rh = passive_read_half(inner).await?;
            let mut leftover = inner.recv_buf.lock().await;
            let s = rh
                .as_mut()
                .expect("passive HTTP read-half handoff returned without ownership");
            let mut chunk = vec![0u8; 4096];
            loop {
                let packet_size = inner.packet_size.load(Ordering::Relaxed);
                match try_extract_frame_limited(&mut leftover, &http, b'\n', packet_size) {
                    Ok(Some(line)) => break line,
                    Ok(None) => {}
                    Err(FrameError::PacketTooLarge) => {
                        leftover.clear();
                        let error = inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
                        *rh = None;
                        if inner.exit_on_close.load(Ordering::Relaxed) != 0 {
                            let _ = inner.write_half.lock().await.take();
                        }
                        return Err(error);
                    }
                }
                let n = match s.read(&mut chunk).await {
                    Ok(n) => n,
                    Err(error) => {
                        return Err(inner
                            .finish_io_error(
                                IoDirection::Read,
                                error,
                                IoErrorDelivery::PassiveCurrent,
                            )
                            .0);
                    }
                };
                if n == 0 {
                    // Peer closed mid-line: discard the partial, return closed.
                    leftover.clear();
                    return Err(inner.finish_peer_eof(PeerEofDelivery::PassiveCurrent));
                }
                inner.stats.record_recv(n);
                leftover.extend_from_slice(&chunk[..n]);
            }
        }
    };

    record_passive_port_body(inner, line.len());
    let state = match inner.http_state.load(Ordering::Relaxed) {
        0 => HttpState::StartLine,
        _ => HttpState::Header,
    };
    let (parsed, next) = parse_line(&line, state);
    let next_byte = match next {
        HttpState::StartLine => 0,
        HttpState::Header => 1,
    };
    inner.http_state.store(next_byte, Ordering::Relaxed);
    Ok(parsed)
}

/// Close a socket synchronously via a cloned `SocketInner` handle.
///
/// Signals the active-mode reader task to stop. The read half drops when the
/// reader task exits (it owns the half directly after `spawn_socket_reader`
/// takes it out of the `Option`), or when the last `Arc` clone of the
/// `SocketInner` releases (passive mode -- no reader task). The write half
/// drops with the last `Arc` clone after the resource table entry is removed.
///
/// This is synchronous (no `.await`). The actual fd close is deferred to
/// the drop of the last `SocketInner` clone, which happens immediately after
/// `gen_tcp:close/1` removes the resource table entry.
///
/// OTP: `gen_tcp:close/1`.
pub fn socket_close(inner: &SocketInner) {
    // OTP: a close with `{linger, {true, 0}}` resets the connection and drops
    // the queue (`inet_drv.c` `tcp_inet_close`/`inet_stop`), so it too must
    // reach a writer parked on a silent peer.
    let abortive = inner.socket_fd.owned_fd().is_some_and(|fd| {
        socket2::SockRef::from(&fd)
            .linger()
            .ok()
            .flatten()
            .is_some_and(|duration| duration.is_zero())
    });
    if abortive {
        inner
            .discard_output
            .store(true, std::sync::atomic::Ordering::Release);
    }
    // Set the durable state BEFORE broadcasting: a waiter that registers after
    // the notification reads the flag instead, so no order of the two loses the
    // close. See `SocketInner::closed`.
    inner
        .closed
        .store(true, std::sync::atomic::Ordering::Release);
    // Wake the active-mode reader AND any passive `gen_tcp:recv/2,3` parked on
    // this descriptor. A receive parked here would otherwise sit on an fd no
    // BEAM process can reach again, where OTP answers `{error, closed}`.
    inner.shutdown.notify_waiters();
    // The halves drop when the last Arc clone of SocketInner releases after
    // the resource table entry is removed by the caller.
}

/// Close a socket and discard any output still queued behind a stalled peer.
///
/// OTP: `tcp_inet_send_timeout` with `send_timeout_close` calls
/// `tcp_desc_close`, which closes the descriptor and drops the queue.
pub fn socket_close_discarding(inner: &SocketInner) {
    inner
        .discard_output
        .store(true, std::sync::atomic::Ordering::Release);
    socket_close(inner);
}

/// Resolve once a close has asked for queued output to be dropped.
async fn output_discarded(inner: &SocketInner) {
    loop {
        let closed = inner.shutdown.notified();
        tokio::pin!(closed);
        closed.as_mut().enable();
        if inner.closed.load(std::sync::atomic::Ordering::Acquire)
            && inner
                .discard_output
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        closed.await;
    }
}

/// The error a closed socket reports to a receive, in flight or not.
///
/// `UnexpectedEof` is what [`crate::classic_error::classic_error_name`] maps to the atom
/// `closed`, which is what OTP's `gen_tcp:recv/2,3` answers on a socket closed
/// under it.
pub(crate) fn socket_closed_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "socket is closed")
}

/// Resolve once this socket has been explicitly closed, immediately if it
/// already has.
///
/// The arm-then-check discipline [`SocketInner::closed`] describes, in one
/// place so every waiter inherits it: register interest in the broadcast
/// first, then read the durable flag. A close that lands before the arm is
/// seen through the flag; one that lands after is seen through the broadcast.
///
/// The notification also wakes I/O after a terminal read transition. Such a
/// wake does not mean `gen_tcp:close/1` ran, so this future re-arms until the
/// durable explicit-close flag is set. Held by a `select!` arm rather than
/// polled, so a receive parked on a descriptor nobody will ever write to still
/// ends when the socket is closed.
pub async fn socket_closed_signal(inner: &SocketInner) {
    loop {
        let closed = inner.shutdown.notified();
        tokio::pin!(closed);
        // `notify_waiters` only reaches waiters already registered when it runs.
        closed.as_mut().enable();
        if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        closed.await;
    }
}

/// Half-close a socket via the duplicated fd kept for socket options.
///
/// OTP: `prim_inet:shutdown/2` maps `read`, `write`, and `read_write` to the
/// platform `shutdown(2)` operation. We keep the Tokio halves in place so
/// later reads or writes observe the OS-level half-close result.
/// Original immediate driver shutdown law, including its error-only WR flag.
pub(crate) fn socket_shutdown_driver_immediate(
    inner: &SocketInner,
    how: std::net::Shutdown,
) -> std::io::Result<()> {
    let result = socket_shutdown(inner, how);
    if result.is_err() && how != std::net::Shutdown::Read {
        inner
            .io_terminal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shutdown_wr_done = true;
    }
    result
}

pub fn socket_shutdown(inner: &SocketInner, how: std::net::Shutdown) -> std::io::Result<()> {
    let result = inner.socket_fd.shutdown(how);

    if matches!(how, std::net::Shutdown::Read | std::net::Shutdown::Both) {
        // Broadcast for the same reason `socket_close` does. No durable flag
        // here: `shutdown(2)` on the read side makes the kernel return EOF, so
        // a receive that arrives later ends on its own and must keep reporting
        // EOF rather than the closed state of a socket that is still open.
        inner.shutdown.notify_waiters();
    }

    result
}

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
fn read_int_opt(fd: &impl AsFd, level: i32, optname: i32) -> Option<i32> {
    let bytes = crate::raw_sockopt::raw_getsockopt(fd, level, optname, 4).ok()?;
    if bytes.len() < 4 {
        return None;
    }
    Some(i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn read_priority_opt(fd: &impl AsFd) -> Option<i32> {
    read_int_opt(fd, libc::SOL_SOCKET, libc::SO_PRIORITY)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn read_priority_opt(_fd: &impl AsFd) -> Option<i32> {
    None
}

impl std::error::Error for ClassicSendfileWorkerUnavailable {}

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
pub(crate) struct KernelOptMask(u32);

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
            "reuseport" => KernelOptField::Reuseport,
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

#[cfg(test)]
mod tests;

/// `inet_drv.c` never reports `EAGAIN`/`EWOULDBLOCK` to the socket owner
/// (`tcp_inet_input` answers 0 and stays armed; `tcp_sendv` and accept do the
/// same) and retries `EINTR` on send. These drive the retry seam with injected
/// errors, so nothing reaches the classifier that names `{tcp_error, S, Reason}`.
#[cfg(test)]
mod transient_io_tests {
    use super::poll_retrying_transient;
    use std::io::{Error, ErrorKind};
    use std::task::{Context, Poll};

    fn poll_script(
        script: &mut Vec<Poll<std::io::Result<usize>>>,
    ) -> (Poll<std::io::Result<usize>>, usize) {
        let mut cx = Context::from_waker(std::task::Waker::noop());
        let mut calls = 0;
        let result = poll_retrying_transient(&mut cx, |_| {
            calls += 1;
            script.remove(0)
        });
        (result, calls)
    }

    #[test]
    fn interrupted_is_retried_in_place() {
        let mut script = vec![
            Poll::Ready(Err(Error::from(ErrorKind::Interrupted))),
            Poll::Ready(Err(Error::from(ErrorKind::Interrupted))),
            Poll::Ready(Ok(7)),
        ];
        let (result, calls) = poll_script(&mut script);
        assert!(matches!(result, Poll::Ready(Ok(7))));
        assert_eq!(calls, 3);
    }

    #[test]
    fn would_block_rearms_instead_of_reporting() {
        let mut script = vec![Poll::Ready(Err(Error::from(ErrorKind::WouldBlock)))];
        let (result, calls) = poll_script(&mut script);
        assert!(matches!(result, Poll::Pending));
        assert_eq!(calls, 1);
    }

    #[test]
    fn real_errors_pass_through() {
        let mut script = vec![Poll::Ready(Err(Error::from(ErrorKind::ConnectionReset)))];
        let (result, _) = poll_script(&mut script);
        assert!(matches!(result, Poll::Ready(Err(e)) if e.kind() == ErrorKind::ConnectionReset));
    }
}
