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

/// A `gen_sctp` descriptor plus the connect handshake state the reader task
/// consults.
pub(crate) struct SctpDescriptor {
    io: tokio::io::unix::AsyncFd<socket2::Socket>,
    /// An active reader can finish one receive while a concurrent mode change
    /// makes the socket passive. Preserve that message for the next passive
    /// receive instead of stranding it in the active delivery channel.
    parked_receive: std::sync::Mutex<std::collections::VecDeque<crate::sctp::DecodedMessage>>,
    /// A `gen_sctp:connect` awaiting its `#sctp_assoc_change{}`.
    ///
    /// On an active socket the reader task owns the descriptor, so the connect
    /// trap cannot read the notification itself. It parks here instead and the
    /// reader hands the matching event over rather than delivering it --
    /// reproducing `inet_sctp:connect_get_assoc/5`, which consumes the message
    /// out of the caller's mailbox.
    pending_connect: std::sync::Mutex<SctpPendingConnects>,
}

/// A receipt for exactly one association waiter. It contains no process term
/// or descriptor coordinate and remains distinct after a waiter is consumed.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct SctpPendingConnectReceipt(u64);

#[derive(Default)]
struct SctpPendingConnects {
    next_receipt: u64,
    waiters: std::collections::VecDeque<crate::sctp::PendingConnect>,
}

impl SctpDescriptor {
    /// Wrap a bound, non-blocking SCTP descriptor.
    pub(crate) fn new(io: tokio::io::unix::AsyncFd<socket2::Socket>) -> Self {
        Self {
            io,
            parked_receive: std::sync::Mutex::new(std::collections::VecDeque::new()),
            pending_connect: std::sync::Mutex::new(SctpPendingConnects::default()),
        }
    }

    /// Return the oldest message read by an active reader after it went
    /// passive, before looking at newer messages in the kernel queue.
    pub(crate) fn take_parked_receive(&self) -> Option<crate::sctp::DecodedMessage> {
        self.parked_receive
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
    }

    /// Retain an in-flight read for the passive path. The active reader stops
    /// reading at zero budget, so at most its one in-flight result is parked.
    pub(crate) fn park_received(&self, message: crate::sctp::DecodedMessage) {
        self.parked_receive
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(message);
    }

    /// The readiness handle, for `readable()` / `writable()`.
    pub(crate) fn io(&self) -> &tokio::io::unix::AsyncFd<socket2::Socket> {
        &self.io
    }

    /// The underlying descriptor, for the option and `msghdr` calls.
    pub(crate) fn socket(&self) -> &socket2::Socket {
        self.io.get_ref()
    }

    /// Park a connect awaiting the association notification from `peer`.
    pub(crate) fn park_pending_connect(
        &self,
        peer: std::net::SocketAddr,
    ) -> Result<
        (
            SctpPendingConnectReceipt,
            tokio::sync::oneshot::Receiver<dreamvm_resources::socket_delivery::SctpEvent>,
        ),
        (),
    > {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut pending = self
            .pending_connect
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = pending.next_receipt.checked_add(1).ok_or(())?;
        pending.waiters.try_reserve(1).map_err(|_| ())?;
        pending.next_receipt = next;
        let receipt = SctpPendingConnectReceipt(next);
        pending.waiters.push_back(crate::sctp::PendingConnect {
            receipt,
            peer,
            reply: tx,
        });
        Ok((receipt, rx))
    }

    /// Take the parked connect if `peer` is the association it is waiting for.
    pub(crate) fn take_pending_connect(
        &self,
        peer: std::net::SocketAddr,
    ) -> Option<crate::sctp::PendingConnect> {
        let mut pending = self
            .pending_connect
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = pending
            .waiters
            .iter()
            .position(|waiter| waiter.peer == peer)?;
        pending.waiters.remove(index)
    }

    /// Retire only the waiter's own receipt on completion or cancellation.
    pub(crate) fn clear_pending_connect(&self, receipt: SctpPendingConnectReceipt) {
        let mut pending = self
            .pending_connect
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = pending
            .waiters
            .iter()
            .position(|waiter| waiter.receipt == receipt)
        {
            pending.waiters.remove(index);
        }
    }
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

fn unsupported_for_sctp() -> std::io::Error {
    std::io::Error::from_raw_os_error(libc::EOPNOTSUPP)
}

// ---------------------------------------------------------------------------
// ListenerState
// ---------------------------------------------------------------------------

/// The live-listener cell: a [`ListenerKind`] behind a `std::sync::Mutex`
/// so that `listener_close` can take it synchronously (no `.await`) while
/// `listener_accept` can clone the inner `Arc` under a brief lock, drop the
/// lock, and then await `accept()` on the cloned reference.
///
/// Wrapping an `Arc<...Listener>` (rather than the listener directly) means
/// `listener_accept` never has to hold the std mutex across an async call:
/// it clones the `Arc`, releases the mutex, and drives `accept` on the clone.
///
/// That clone is also why the cell carries `closed`. An accept parked on the
/// cloned `Arc` keeps the listening descriptor open on its own, so emptying the
/// cell does not end it: without a wakeup, `gen_tcp:close/1` on a listen socket
/// leaves every `gen_tcp:accept/1` blocked in another process parked forever,
/// where OTP returns `{error, closed}` to each of them. [`SocketInner`] carries
/// the same signal for the connected-socket read path and for the same reason.
pub(crate) struct ListenerShared {
    /// The live descriptor; `None` once the listener has been closed.
    state: std::sync::Mutex<ListenerDescriptorState>,
    /// Wakes every accept parked on this listener when it is closed.
    closed: tokio::sync::Notify,
}

struct ListenerDescriptorState {
    kind: Option<ListenerKind>,
    pending_accepts: usize,
    multi_accepting: bool,
}

struct ListenerAcceptMembership<'a> {
    cell: &'a ListenerShared,
    admitted: bool,
}

impl ListenerAcceptMembership<'_> {
    fn admit(&mut self) {
        if self.admitted {
            return;
        }
        let mut state = self
            .cell
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.kind.is_none() {
            return;
        }
        state.pending_accepts = state
            .pending_accepts
            .checked_add(1)
            .expect("pending accepts are bounded by admitted operations");
        if state.pending_accepts > 1 {
            state.multi_accepting = true;
        }
        self.admitted = true;
    }
}

impl Drop for ListenerAcceptMembership<'_> {
    fn drop(&mut self) {
        if !self.admitted {
            return;
        }
        let mut state = self
            .cell
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.pending_accepts -= 1;
        if state.pending_accepts == 0 {
            state.multi_accepting = false;
        }
    }
}

impl ListenerShared {
    /// Clone the live descriptor out from under the mutex, or `None` if the
    /// listener has been closed. Never held across an `.await`.
    pub(crate) fn kind(&self) -> Option<ListenerKind> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kind
            .clone()
    }
}

impl ListenerShared {
    pub(crate) fn descriptor_status(&self) -> u32 {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.kind.is_none() {
            return 0;
        }
        1 | 8
            | if state.pending_accepts == 0 {
                0
            } else if state.multi_accepting {
                32 | 256
            } else {
                32
            }
    }
}

pub(crate) type ListenerCell = Arc<ListenerShared>;

/// Resource state for a bound-and-listening TCP socket.
///
/// The inner `TcpListener` is wrapped in a `ListenerCell` so that BIF callers
/// can clone the cell from within `Resource::with_value` and then drive async
/// or sync operations outside the closure boundary.
///
/// Closing a `ListenerState` resource drops the `Arc<TcpListener>` in the
/// cell, which closes the OS file descriptor when the last clone releases.
///
/// OTP: `gen_tcp:listen/2` returns an opaque socket handle.
/// `lib/kernel/src/gen_tcp.erl:listen/2`
pub struct ListenerState {
    port_activity: Option<dreamvm_resources::port_profile::PortActivitySource>,
    /// Shared, synchronously-lockable listener cell.
    inner: ListenerCell,
    /// The local address the listener is bound to, captured at construction.
    local_addr: Endpoint,
    /// The owning process pid -- initially the process that called
    /// `gen_tcp:listen/2`, updated by `controlling_process/2`.
    ///
    /// Recorded so the owner-EOL sweep (`close_owned_sockets_for_owner`) can
    /// release the listen fd if the owning process exits without
    /// `gen_tcp:close/1`. A listen socket *is* handed off via
    /// `controlling_process/2` in practice -- OTP `ssh` opens its listen socket
    /// in a short-lived `ssh_lsocket` provider process, transfers control to the
    /// acceptor supervisor, then lets the provider exit. If the owner stayed
    /// fixed at creation, the provider's exit would reap the live listen socket
    /// out from under the acceptor (the acceptor's next `accept` sees
    /// `{error, closed}`). So the owner must move with `controlling_process/2`.
    /// Interior-mutable (mirrors `SocketState::owner`). `None` only for listeners
    /// created off a scheduler slot (unit tests), which the sweep never runs
    /// against.
    owner: std::sync::Mutex<Option<Pid>>,
    /// The `{mode, binary | list}` the listen socket was opened with.
    ///
    /// `true` == binary. OTP's `gen_tcp` default is list; a listener opened with
    /// an explicit `binary` / `{mode, binary}` records `true` here so the
    /// sockets it `accept`s inherit binary mode -- exactly as OTP does (the
    /// accepted descriptor inherits the listen socket's options). `inets`'
    /// httpd acceptor relies on this: it opens its listen socket with `binary`
    /// and reads each accepted connection as a binary without re-setting mode.
    ///
    /// The full open-time soft-option set the listen socket was created with.
    /// Every socket this listener `accept`s inherits the whole set (`{mode, _}`,
    /// `{packet, _}`, `{header, _}`, `{buffer, _}`, ...), matching OTP's
    /// accepted-descriptor option inheritance: `ranch`/`cowboy` and `inets`
    /// httpd open the listen socket with `{packet, _}` / `binary` and read each
    /// accepted connection without re-setting those options. DREAM previously
    /// inherited only `{mode, _}`, so an accepted socket under a `{packet, N}`
    /// listener stayed raw and never reassembled framed messages.
    ///
    /// Interior-mutable: `inet:setopts` on the listen socket mutates the
    /// inherited set (a later `accept` then carries the updated options), and the
    /// `buffer` recbuf-tracking is updated here on a `{recbuf, _}` setopts.
    soft_opts: std::sync::Mutex<SoftOpts>,
    /// The `{active, _}` mode accepted sockets inherit from this listen socket.
    ///
    /// `SoftOpts` deliberately does NOT carry `active` (it is not a store-only
    /// soft flag -- it drives the reader-task lifecycle), so accepted-socket
    /// active-mode inheritance is recorded here separately. Every `listen`
    /// overwrites this via `active_mode_from_listen_opts`, whose
    /// seed is `True` -- the OTP `inet` default -- so a listener opened
    /// without `{active, _}` inherits ACTIVE accepted sockets exactly like
    /// OTP, and an explicit listen-opt `{active, _}` (last one wins)
    /// overrides. The `Passive` initializer below is only the pre-listen
    /// placeholder for off-slot construction (unit tests).
    ///
    /// Interior-mutable to mirror `soft_opts`: an `inet:setopts` on the listen
    /// socket may change the active mode later `accept`s inherit.
    listen_active: std::sync::Mutex<dreamvm_resources::socket_delivery::ActiveMode>,
    /// VM-owned wire counters inherited by every accepted socket.
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
}

impl ListenerState {
    pub(crate) fn classic_backend_module(&self) -> Option<&'static str> {
        match Some(&self.local_addr) {
            Some(Endpoint::Inet(std::net::SocketAddr::V4(_))) => Some("inet_tcp"),
            Some(Endpoint::Inet(std::net::SocketAddr::V6(_))) => Some("inet6_tcp"),
            Some(Endpoint::Unix(_)) => Some("local_tcp"),
            None => None,
        }
    }

    pub(crate) fn with_classic_activity(
        mut self,
        source: dreamvm_resources::port_profile::PortActivitySource,
    ) -> Self {
        assert!(
            self.port_activity.is_none(),
            "one classic listener receives its canonical activity source once"
        );
        self.port_activity = Some(source);
        self
    }
    pub(crate) fn classic_activity(
        &self,
    ) -> Option<&dreamvm_resources::port_profile::PortActivitySource> {
        self.port_activity.as_ref()
    }

    /// Wrap a live listen socket in `ListenerState`, recording the owning pid
    /// and the full open-time soft-option set the listen socket was created with
    /// (inherited by every socket this listener `accept`s).
    ///
    /// `local_addr` is the listener's bound endpoint (an IP `{Addr, Port}` for
    /// the inet families, or a `{local, Path}` for a Unix-domain listener),
    /// computed by the caller because a Unix listener's path is not recoverable
    /// from a `SocketAddr`. `owner` is the process that called `gen_tcp:listen/2`
    /// (captured from the scheduler slot via `async_bif::current_pid()`); `None`
    /// for off-slot construction (unit tests).
    pub(crate) fn new(
        listener: ListenerKind,
        local_addr: Endpoint,
        owner: Option<Pid>,
        soft_opts: SoftOpts,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        Self {
            port_activity: None,
            inner: Arc::new(ListenerShared {
                state: std::sync::Mutex::new(ListenerDescriptorState {
                    kind: Some(listener),
                    pending_accepts: 0,
                    multi_accepting: false,
                }),
                closed: tokio::sync::Notify::new(),
            }),
            local_addr,
            owner: std::sync::Mutex::new(owner),
            soft_opts: std::sync::Mutex::new(soft_opts),
            listen_active: std::sync::Mutex::new(
                dreamvm_resources::socket_delivery::ActiveMode::Passive,
            ),
            io_accounting,
        }
    }

    /// The `{active, _}` mode every accepted socket inherits (set at listen
    /// time via [`Self::set_listen_active`] from `active_mode_from_listen_opts`,
    /// whose seed is the OTP default `True`).
    pub(crate) fn listen_active(&self) -> dreamvm_resources::socket_delivery::ActiveMode {
        *self
            .listen_active
            .lock()
            .expect("listener listen_active mutex poisoned")
    }

    /// Record the `{active, _}` mode accepted sockets inherit (from the listen
    /// opts, or a later `inet:setopts` on the listen socket).
    pub(crate) fn set_listen_active(&self, mode: dreamvm_resources::socket_delivery::ActiveMode) {
        *self
            .listen_active
            .lock()
            .expect("listener listen_active mutex poisoned") = mode;
    }

    /// The current soft-option set every accepted socket inherits.
    pub(crate) fn soft_opts(&self) -> SoftOpts {
        self.soft_opts
            .lock()
            .expect("listener soft_opts mutex poisoned")
            .clone()
    }

    pub(crate) fn io_accounting(&self) -> Arc<dreamvm_resources::io_accounting::IoAccounting> {
        Arc::clone(&self.io_accounting)
    }

    /// Mutate the inherited soft-option set under the lock (a `setopts` on the
    /// listen socket; the change is carried by every later `accept`).
    pub(crate) fn update_soft_opts(&self, f: impl FnOnce(&mut SoftOpts)) {
        f(&mut self
            .soft_opts
            .lock()
            .expect("listener soft_opts mutex poisoned"))
    }

    /// Return the local address (bound address) of this listener.
    pub(crate) fn local_addr(&self) -> Endpoint {
        self.local_addr.clone()
    }

    /// Return the current owning process pid, if one is recorded.
    pub(crate) fn owner(&self) -> Option<Pid> {
        self.owner
            .lock()
            .expect("listener owner mutex poisoned")
            .clone()
    }

    /// Re-home the listener to a new owning process. Called by
    /// `gen_tcp:controlling_process/2` so the owner-EOL sweep follows the live
    /// controlling process rather than the original `gen_tcp:listen/2` caller.
    pub(crate) fn set_owner(&self, pid: Pid) {
        *self.owner.lock().expect("listener owner mutex poisoned") = Some(pid);
    }

    /// Read the same live descriptor used by accept and socket options.
    #[cfg(not(feature = "getopts-requested-kernel"))]
    pub(crate) fn kernel_opts(&self) -> Option<KernelOptSnapshot> {
        self.inner.kind().map(|kind| kind.kernel_opts())
    }

    #[cfg(feature = "getopts-requested-kernel")]
    pub(crate) fn requested_kernel_opts(&self, mask: KernelOptMask) -> Option<KernelOptSnapshot> {
        self.inner
            .kind()
            .map(|kind| kind.requested_kernel_opts(mask))
    }

    /// Read a raw option while retaining the exact current listener descriptor.
    pub(crate) fn raw_getopt_buffer(
        &self,
        level: i32,
        name: i32,
        bytes: Vec<u8>,
    ) -> Option<std::io::Result<Vec<u8>>> {
        self.inner.kind().map(|kind| {
            crate::raw_sockopt::raw_getsockopt_buffer_ordinal(kind.as_raw_fd(), level, name, bytes)
        })
    }

    /// Clone the inner `ListenerCell` so the caller can drive accept or close
    /// outside a `Resource::with_value` closure boundary.
    pub(crate) fn clone_inner(&self) -> ListenerCell {
        Arc::clone(&self.inner)
    }
}

/// The error a closed listener reports to an accept, in flight or not.
///
/// `UnexpectedEof` is what [`crate::classic_error::classic_error_name`] maps to the atom
/// `closed`, which is what OTP's `gen_tcp:accept/1,2` answers on a listen
/// socket that was closed under it (`prim_inet:accept` over a dead port).
fn listener_closed_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "listener is closed")
}

/// Drive an accept on a cloned `ListenerCell`.
///
/// Clones the inner listener `Arc` under the std mutex (brief lock), drops the
/// mutex, then awaits `accept()` on the cloned reference. The std mutex is never
/// held across an `.await`. The accepted connection is returned as an
/// [`AcceptedStream`] tagged by address family; the peer address is discarded
/// (a connected socket recovers it via `getpeername` in [`SocketState::new`]).
///
/// Races [`listener_close`] against the accept: the cloned `Arc` holds the
/// listening descriptor open independently of the cell, so emptying the cell
/// would otherwise leave this accept parked on a live fd that no BEAM process
/// can ever reach. OTP wakes every blocked acceptor with `{error, closed}`
/// instead, and `Mix.Sync.Lock` depends on exactly that: its lock holder's
/// `accept_loop` process exits when the listen socket closes, and *that exit*
/// is what closes the accepted sockets a waiting process is blocked reading.
///
/// The close signal is armed before the cell is read, so a close landing
/// between the read and the `select!` is still observed rather than missed.
///
/// OTP: `gen_tcp:accept/1,2`.
pub async fn listener_accept(cell: &ListenerCell) -> Result<AcceptedStream, std::io::Error> {
    let closed = cell.closed.notified();
    tokio::pin!(closed);
    // Register interest first: `notify_waiters` only reaches waiters already
    // registered when it runs.
    closed.as_mut().enable();

    // Briefly lock to clone the Arc; drop the guard before any await.
    let Some(kind) = cell.kind() else {
        return Err(listener_closed_error());
    };
    let mut membership = ListenerAcceptMembership {
        cell,
        admitted: false,
    };
    let already_accepting = cell
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pending_accepts
        != 0;
    if already_accepting {
        membership.admit();
    }
    let operation = async {
        match &kind {
            ListenerKind::External(listener) => {
                let socket = listener
                    .async_io(tokio::io::Interest::READABLE, || {
                        listener.descriptor().accept()
                    })
                    .await?;
                let socket = socket2::Socket::from(socket);
                tokio::io::unix::AsyncFd::new(socket)
                    .map(|socket| AcceptedStream::Registered(Arc::new(socket)))
            }
            ListenerKind::Tcp(l) => l.accept().await.map(|(s, _)| AcceptedStream::Tcp(s)),
            ListenerKind::Registered(listener) => {
                let (socket, _) = listener
                    .async_io(tokio::io::Interest::READABLE, |listener| listener.accept())
                    .await?;
                socket.set_nonblocking(true)?;
                tokio::io::unix::AsyncFd::new(socket)
                    .map(|socket| AcceptedStream::Registered(Arc::new(socket)))
            }
            ListenerKind::Unix(l) => l.accept().await.map(|(s, _)| AcceptedStream::Unix(s)),
        }
    };
    tokio::pin!(operation);
    // Like inet_drv ACCEPT, an immediately completed first accept never
    // installs pending membership. Multi-accept mode persists until empty.
    let accepted = std::future::poll_fn(|cx| {
        let result = std::future::Future::poll(operation.as_mut(), cx);
        if result.is_pending() {
            membership.admit();
        }
        result
    });
    tokio::select! {
        accepted = accepted => accepted,
        () = &mut closed => Err(listener_closed_error()),
    }
}

/// Close a listener synchronously via a cloned `ListenerCell`.
///
/// Takes the `Arc<TcpListener>` out of the cell and wakes every accept parked
/// on it; when the last `Arc` clone releases, the OS listening fd is closed.
/// This is synchronous (no `.await`). Idempotent: closing twice empties an
/// already-empty cell and wakes nobody.
///
/// OTP: `gen_tcp:close/1`.
pub fn listener_close(cell: &ListenerCell) {
    let _ = cell
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .kind
        .take();
    cell.closed.notify_waiters();
}

// ---------------------------------------------------------------------------
// SocketState
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IoDirection {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TerminalReason {
    Closed,
    ConnectionReset,
    PacketTooLarge,
}

impl TerminalReason {
    fn into_error(self) -> std::io::Error {
        match self {
            Self::Closed => {
                std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "socket is closed")
            }
            Self::ConnectionReset => std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "connection reset by peer",
            ),
            Self::PacketTooLarge => packet_too_large_error(),
        }
    }
}

/// The inet driver's one-way terminal transition after a reset-like I/O error.
#[derive(Debug, Default)]
struct IoTerminal {
    read_closed: bool,
    write_closed: bool,
    /// A peer EOF or read-side terminal error with `exit_on_close = false`
    /// remains observable as `closed` on every later receive while the write
    /// direction stays open. A shown reset is retained separately in
    /// `delayed_read` only until its first delivery.
    read_half_closed: bool,
    /// An oversized framed packet with `exit_on_close = false` disables the
    /// inet driver's read selection without declaring peer EOF. Later passive
    /// receives therefore remain pending until their own timeout, while the
    /// write direction stays live.
    packet_read_disabled: bool,
    delayed_read: Option<TerminalReason>,
    delayed_write: Option<TerminalReason>,
    active_notice: Option<TerminalReason>,
    /// OTP's `TCP_ADDF_SHUTDOWN_WR_DONE` flag.
    ///
    /// The inet driver sets this only after a queued asynchronous write
    /// shutdown completes (and, unusually, on the immediate syscall-error
    /// arm), not when `TCP_REQ_SHUTDOWN` succeeds immediately. DREAM's current
    /// shutdown API performs only that immediate syscall and has no queued
    /// completion event, so production leaves this false.
    shutdown_wr_done: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NormalizedTerminal {
    Reset,
    ExplicitWriteShutdown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PeerEofDelivery {
    /// This passive receive observed EOF and returns `closed` now.
    PassiveCurrent,
    /// This passive raw receive already has data to return. Preserve `closed`
    /// for the next receive.
    PassiveAfterData,
    /// The background reader owns the read half. Its current active budget
    /// decides between an active notice and a delayed passive result.
    ActiveReader,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IoErrorDelivery {
    /// A synchronous BIF call returns this operation's terminal reason now.
    PassiveCurrent,
    /// The background reader owns the read operation. Its remaining active
    /// budget selects an active notice or a delayed passive receive result.
    ActiveReader,
}

fn normalized_terminal(
    direction: IoDirection,
    kind: std::io::ErrorKind,
    shutdown_wr_done: bool,
    windows: bool,
) -> Option<NormalizedTerminal> {
    if kind == std::io::ErrorKind::ConnectionReset
        || (windows && kind == std::io::ErrorKind::ConnectionAborted)
        || (direction == IoDirection::Write
            && kind == std::io::ErrorKind::BrokenPipe
            && !shutdown_wr_done)
    {
        return Some(NormalizedTerminal::Reset);
    }
    if direction == IoDirection::Write && kind == std::io::ErrorKind::BrokenPipe && shutdown_wr_done
    {
        return Some(NormalizedTerminal::ExplicitWriteShutdown);
    }
    None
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

// OTP inet_drv retains incremental floating histories. This scalar lock
// serializes counters and preadmitted output-empty associations. Notice
// publication and wake callbacks run only after releasing this lock.
#[derive(Debug, Default)]
struct SocketStatsHistory {
    recv_avg: f64,
    recv_dvi: f64,
    send_avg: f64,
    deferred_shutdown: Option<PreparedDeferredShutdown>,
    empty_out_first: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    empty_out_batches: Option<Vec<OutputSubscriptionBatch>>,
}

// Original weak resource avoids a Stats -> SocketInner -> Stats ownership cycle.
pub(crate) struct PreparedDeferredShutdown {
    source: dreamvm_resources::WeakResource<SocketState>,
    how: std::net::Shutdown,
    notice: dreamvm_resources::socket_delivery::PreparedSocketNotice,
}
impl std::fmt::Debug for PreparedDeferredShutdown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedDeferredShutdown")
            .field("how", &self.how)
            .finish_non_exhaustive()
    }
}
impl PreparedDeferredShutdown {
    pub(crate) fn new(
        source: dreamvm_resources::WeakResource<SocketState>,
        how: std::net::Shutdown,
        notice: dreamvm_resources::socket_delivery::PreparedSocketNotice,
    ) -> Self {
        Self {
            source,
            how,
            notice,
        }
    }
    fn finish(self) {
        let Some(source) = self.source.upgrade() else {
            return;
        };
        let Ok(inner) = source.with_value(SocketState::clone_inner) else {
            return;
        };
        if !socket_driver_is_connected(&inner) {
            return;
        }
        match inner.socket_fd.shutdown(self.how) {
            Ok(()) => {
                inner
                    .io_terminal
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .shutdown_wr_done = true;
                if self.how == std::net::Shutdown::Both {
                    inner.shutdown.notify_waiters();
                }
            }
            Err(error) => {
                // tcp_shutdown_error calls tcp_send_or_shutdown_error directly;
                // it does not apply tcp_send_error's EPIPE reset conversion.
                let active = inner
                    .active_budget
                    .load(std::sync::atomic::Ordering::SeqCst)
                    != 0;
                let shown_reset = error.raw_os_error() == Some(libc::ECONNRESET)
                    && inner
                        .show_econnreset
                        .load(std::sync::atomic::Ordering::Relaxed);
                {
                    let mut terminal = inner
                        .io_terminal
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    terminal.read_closed = true;
                    terminal.write_closed = true;
                    terminal.active_notice = None;
                    if !active {
                        // tcp_inet_output replies at the low watermark before
                        // the subsequent zero-queue tcp_shutdown_async. There is
                        // no blocking caller left to receive this shutdown error.
                        let reason = if shown_reset {
                            TerminalReason::ConnectionReset
                        } else {
                            TerminalReason::Closed
                        };
                        terminal.delayed_read = Some(reason);
                        terminal.delayed_write = Some(reason);
                    }
                }
                let _ = inner.socket_fd.shutdown_terminal(std::net::Shutdown::Both);
                inner.shutdown.notify_waiters();
                let close_port = active
                    && inner
                        .exit_on_close
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != 0;
                self.notice.commit_driver_failure(
                    if active && shown_reset {
                        Some(erly_symbols::Atom::known("econnreset"))
                    } else {
                        None
                    },
                    active,
                    close_port,
                );
            }
        }
    }
}

// inet_drv accepts a one-byte unknown direction while output is pending;
// it installs no pending flag. With an empty queue the syscall rejects it.
pub(crate) fn socket_shutdown_driver_invalid(inner: &SocketInner) -> std::io::Result<()> {
    let history = inner
        .stats
        .history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let pending = inner
        .stats
        .pending_send
        .load(std::sync::atomic::Ordering::SeqCst);
    drop(history);
    if pending != 0 {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(libc::EINVAL))
    }
}

/// Existing terminal state carries descriptor disconnect independently of
/// explicit Resource close, whose notify may bypass delayed receive errors.
pub(crate) fn socket_driver_is_connected(inner: &SocketInner) -> bool {
    let terminal = inner
        .io_terminal
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    !(inner.closed.load(std::sync::atomic::Ordering::Acquire)
        || terminal.read_closed && terminal.write_closed)
}

/// Recheck the actual driver queue under its existing scalar lock before effect.
pub(crate) fn socket_shutdown_driver_or_defer(
    inner: &SocketInner,
    how: std::net::Shutdown,
    mut prepared: PreparedDeferredShutdown,
) -> std::io::Result<()> {
    let mut history = inner
        .stats
        .history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if inner
        .stats
        .pending_send
        .load(std::sync::atomic::Ordering::SeqCst)
        == 0
    {
        drop(history);
        drop(prepared);
        return socket_shutdown_driver_immediate(inner, how);
    }
    if let Some(original) = history.deferred_shutdown.as_mut() {
        if how == std::net::Shutdown::Write {
            original.how = how;
        }
        drop(history);
        drop(prepared);
    } else {
        prepared.how = how;
        history.deferred_shutdown = Some(prepared);
        drop(history);
    }
    Ok(())
}

// OTP tcp_inet_output publishes output-empty subscribers before deferred shutdown.
fn publish_output_drain(
    deferred: Option<PreparedDeferredShutdown>,
    first: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    batches: Option<Vec<OutputSubscriptionBatch>>,
) {
    let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        publish_empty_out_notices(first, batches)
    }))
    .err();
    let later = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Some(deferred) = deferred {
            deferred.finish();
        }
    }))
    .err();
    match (incident, later) {
        (Some(first), Some(later)) => {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)));
            std::panic::resume_unwind(first);
        }
        (Some(incident), None) | (None, Some(incident)) => std::panic::resume_unwind(incident),
        (None, None) => {}
    }
}

// One preadmitted association batch, matching inet_drv's first subscriber
// followed by insertion after that first seat. It is not a delivery queue.
#[derive(Debug)]
struct OutputSubscriptionBatch {
    first: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    rest: Vec<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    next: Option<Vec<OutputSubscriptionBatch>>,
}

/// Allocation-complete subscriber custody before the scalar snapshot commits.
#[derive(Debug)]
pub(crate) struct PreparedOutputSubscriptions {
    stats: Arc<SocketStats>,
    batch: Option<Vec<OutputSubscriptionBatch>>,
}

impl PreparedOutputSubscriptions {
    pub(crate) fn try_new(
        stats: Arc<SocketStats>,
        mut notices: Vec<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    ) -> Result<
        Self,
        (
            std::collections::TryReserveError,
            Vec<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
        ),
    > {
        let mut batch = Vec::new();
        if let Err(error) = batch.try_reserve_exact(1) {
            return Err((error, notices));
        }
        let first = if notices.is_empty() {
            None
        } else {
            Some(notices.remove(0))
        };
        batch.push(OutputSubscriptionBatch {
            first,
            rest: notices,
            next: None,
        });
        Ok(Self {
            stats,
            batch: Some(batch),
        })
    }

    /// Capture the exact quantity and install every duplicate subscription once.
    /// A zero snapshot returns original unused credits for postloan cancellation.
    pub(crate) fn commit(mut self) -> (u32, Option<Self>) {
        let mut history = self
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = self
            .stats
            .pending_send
            .load(std::sync::atomic::Ordering::SeqCst);
        if pending == 0 {
            drop(history);
            return (0, Some(self));
        }
        let mut batch = self
            .batch
            .take()
            .expect("one subscription batch commits once");
        if history.empty_out_first.is_none() {
            history.empty_out_first = batch[0].first.take();
        }
        batch[0].next = history.empty_out_batches.take();
        history.empty_out_batches = Some(batch);
        drop(history);
        (pending as u32, None)
    }
}

fn publish_empty_out_notices(
    first: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    mut batches: Option<Vec<OutputSubscriptionBatch>>,
) {
    // Callback panics cannot strand later accepted subscription credits.
    let mut incident = None;
    let mut publish = |notice: dreamvm_resources::socket_delivery::PreparedSocketNotice| {
        if let Err(payload) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notice.commit()))
        {
            if incident.is_none() {
                incident = Some(payload);
            } else {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)));
            }
        }
    };
    if let Some(first) = first {
        publish(first);
    }
    while let Some(mut batch) = batches {
        let mut node = batch
            .pop()
            .expect("one preadmitted batch owns one metadata node");
        assert!(batch.is_empty());
        batches = node.next.take();
        while let Some(notice) = node.rest.pop() {
            publish(notice);
        }
        if let Some(first) = node.first.take() {
            publish(first);
        }
    }
    if let Some(incident) = incident {
        std::panic::resume_unwind(incident);
    }
}

/// Per-socket driver counters and the exact accepted ordinary send remainder.
/// The scalar history lock serializes each producer and query cohort; relaxed
/// atomics remain the compatibility projections used by existing observers.
#[derive(Debug)]
pub(crate) struct SocketStats {
    history: std::sync::Mutex<SocketStatsHistory>,
    pending_send: std::sync::atomic::AtomicU64,
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    pub(crate) recv_oct: std::sync::atomic::AtomicU64,
    pub(crate) recv_cnt: std::sync::atomic::AtomicU64,
    pub(crate) recv_max: std::sync::atomic::AtomicU64,
    pub(crate) send_oct: std::sync::atomic::AtomicU64,
    pub(crate) send_cnt: std::sync::atomic::AtomicU64,
    pub(crate) send_max: std::sync::atomic::AtomicU64,
}

impl Drop for SocketStats {
    fn drop(&mut self) {
        // Final socket custody cancels unused credits without recursive batch
        // destruction. No history guard or queue publication is retained.
        let history = self
            .history
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let deferred = history.deferred_shutdown.take();
        let first = history.empty_out_first.take();
        let mut batches = history.empty_out_batches.take();
        drop(deferred);
        drop(first);
        while let Some(mut batch) = batches {
            let mut node = batch.pop().expect("one preadmitted subscription node");
            batches = node.next.take();
            drop(node);
        }
    }
}

impl SocketStats {
    pub(crate) fn new(io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>) -> Self {
        Self {
            history: std::sync::Mutex::new(SocketStatsHistory::default()),
            pending_send: std::sync::atomic::AtomicU64::new(0),
            io_accounting,
            recv_oct: std::sync::atomic::AtomicU64::new(0),
            recv_cnt: std::sync::atomic::AtomicU64::new(0),
            recv_max: std::sync::atomic::AtomicU64::new(0),
            send_oct: std::sync::atomic::AtomicU64::new(0),
            send_cnt: std::sync::atomic::AtomicU64::new(0),
            send_max: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Record one completed receive of `n` bytes: bump `recv_oct` by `n`,
    /// `recv_cnt` by one, and raise `recv_max` to `n` if larger. An accepted
    /// zero-length datagram counts. TCP EOF paths do not call this producer.
    pub(crate) fn record_recv(&self, n: usize) {
        // Node-wide `statistics(io)` input aggregate. In C BEAM a `gen_tcp` /
        // `gen_udp` socket is an `inet_drv` port, so the driver bumps the global
        // `bytes_in` at the same read-accounting point it bumps this per-socket
        // `recv_oct`. This mirror keeps DREAM's `statistics(io)` in step. Every
        // TCP recv path (passive, framed, http, active-mode reader) funnels
        // through here, so this single site covers them all. Process-global and
        // reachable off the scheduler slot (async trap futures poll off-slot).
        self.io_accounting.record_input(n);
        use std::sync::atomic::Ordering::Relaxed;
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bytes = n as u64;
        let count = (self.recv_cnt.load(Relaxed) as usize)
            .wrapping_add(1)
            .max(1) as u64;
        self.recv_oct.fetch_add(bytes, Relaxed);
        self.recv_cnt.store(count, Relaxed);
        self.recv_max.fetch_max(bytes, Relaxed);
        let avg = history.recv_avg + (bytes as f64 - history.recv_avg) / count as f64;
        let dvi = history.recv_dvi + ((bytes as f64 - avg) - history.recv_dvi) / count as f64;
        history.recv_avg = avg;
        history.recv_dvi = dvi;
    }

    /// Record one accepted output of `n` bytes, including zero-length output.
    pub(crate) fn record_send(&self, n: usize) {
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.record_send_locked(&mut history, n);
    }

    fn record_send_locked(&self, history: &mut SocketStatsHistory, n: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        self.io_accounting.record_output(n);
        let bytes = n as u64;
        let count = (self.send_cnt.load(Relaxed) as usize)
            .wrapping_add(1)
            .max(1) as u64;
        self.send_oct.fetch_add(bytes, Relaxed);
        self.send_cnt.store(count, Relaxed);
        self.send_max.fetch_max(bytes, Relaxed);
        let avg = history.send_avg + (bytes as f64 - history.send_avg) / count as f64;
        history.send_avg = avg;
    }

    /// Observe the actual accepted output remainder without reply-width truncation.
    pub(crate) fn pending_output_bytes(&self) -> u64 {
        self.pending_send.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Snapshot one scalar driver cohort using inet_drv reply widths.
    pub(crate) fn snapshot(&self) -> [u64; 10] {
        use std::sync::atomic::Ordering::Relaxed;
        let history = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let word = |value: u64| u64::from(value as u32);
        [
            self.recv_oct.load(Relaxed),
            word(self.recv_cnt.load(Relaxed)),
            word(self.recv_max.load(Relaxed)),
            word(history.recv_avg as u64),
            word(history.recv_dvi.abs() as u64),
            self.send_oct.load(Relaxed),
            word(self.send_cnt.load(Relaxed)),
            word(self.send_max.load(Relaxed)),
            word(history.send_avg as u64),
            word(self.pending_send.load(Relaxed)),
        ]
    }
}

/// Packet-framing mode for the `packet` inet option.
///
/// `getopts` round-trips every stored value. On the passive `recv` path,
/// DREAM applies framing on both passive receive and active delivery. Supported
/// modes include line, length-prefixed, HTTP, Sun RPC, TPKT, ASN.1, CDR, and
/// FastCGI. `raw`/`0` is unframed.
///
/// OTP: `prim_inet:type_opt_1(packet)` enum. DREAM stores
/// the named atom (`raw`, `line`, `http`, ...) or the integer length-prefix
/// width (`0`/`1`/`2`/`4`) verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PacketMode {
    /// An unrecognized raw inet-driver packet enum word.
    DriverWord(i32),
    /// `{packet, N}` -- N-byte length prefix (N in {0,1,2,4}); 0 == raw.
    Size(u8),
    /// `{packet, Atom}` -- a named framing mode (`raw`, `line`, `http`, ...).
    Named(String),
}

/// Soft inet-driver options stored on a [`SocketState`].
///
/// These are the `INET_LOPT_*` driver-local flags. DREAM stores them so
/// `getopts` round-trips what a consumer set, even where the option has no
/// behavioural effect on a tokio stream. Defaults match OTP's inet driver
/// initial state for a `gen_tcp` socket.
#[derive(Clone, Debug)]
pub struct SoftOpts {
    /// Original driver network namespace bytes, including any embedded NUL.
    pub(crate) namespace: Option<std::sync::Arc<[u8]>>,
    /// Raw inet driver mode word, also set by `binary` / `list` aliases.
    /// Zero selects list output; any nonzero raw driver word selects binary.
    /// Typed option setters publish only zero or one. Default binary for `gen_tcp` (`inet:translate` adds
    /// `{mode, binary}` from a bare `binary`, `inet.erl:3130`). Honoured on both
    /// the active-mode reader path (mirrored to `SocketInner::binary_mode`) and
    /// the passive `recv` path: `list` delivers the payload -- of `{tcp, S, Data}`
    /// in active mode, of `{ok, Data}` from `gen_tcp:recv` in passive mode -- as
    /// an Erlang string of byte integers (raw and line/length framings alike),
    /// matching OTP and required by `ssh`'s line-mode version-exchange banner
    /// read. OTP delivers list-mode bytes identically for active and passive recv
    /// (`inet_drv.c` builds a list payload when `INET_MODE_LIST` is set).
    ///
    /// OTP: `prim_inet:type_opt_1(mode)` enum (`prim_inet.erl:1765`).
    pub binary_mode: i32,
    /// `{packet, _}` framing mode. Default `Size(0)` (raw).
    ///
    /// OTP: `prim_inet:type_opt_1(packet)` (`prim_inet.erl:1746`).
    pub packet: PacketMode,
    /// `{buffer, N}` -- the inet driver's userspace read-buffer size. cowboy's
    /// dynamic-buffer logic resizes this at runtime via `setopts`. DREAM reads
    /// into tokio's own buffers, so this is store-only. Default 9216 matches the
    /// inet driver's `INET_BUFFER_TCP_DEFAULT` / `INET_BUFFER_UDP_DEFAULT`
    /// (`inet_drv.c:1050,1053`).
    ///
    /// The driver auto-tracks this off `recbuf`: setting `{recbuf, N}` bumps
    /// `buffer` to `N` when `buffer` was *not* explicitly set and `N > buffer`
    /// (`inet_drv.c:7325` -- `desc->bufsz = ival` under `!INET_FLG_BUFFER_SET`).
    /// `buffer_explicit` records whether the user pinned it, mirroring
    /// `INET_FLG_BUFFER_SET`.
    ///
    /// OTP: `prim_inet:type_opt_1(buffer)` -> `int` (`prim_inet.erl:1740`).
    pub buffer: u32,
    /// Whether `{buffer, N}` was set explicitly (mirrors `INET_FLG_BUFFER_SET`).
    /// While `false`, a `{recbuf, N}` set may auto-bump `buffer` to track it.
    pub buffer_explicit: bool,
    /// `{priority, N}` -- `SO_PRIORITY`. The value is applied to the live host
    /// descriptor through the crate's existing raw-sockopt seam. Keeping the
    /// requested value here lets connect-time and accepted-socket construction
    /// carry the option before a descriptor is available. `getopts` reads the
    /// live kernel value instead. Default 0.
    ///
    /// OTP: `prim_inet:type_opt_1(priority)` -> `int` (`prim_inet.erl:1721`).
    pub priority: i32,
    /// Whether the user supplied `{priority, N}`. A connected socket should not
    /// write the default zero merely because `SoftOpts` has a default value: a
    /// host may assign a non-zero default that the caller did not request.
    pub priority_explicit: bool,
    /// `{delay_send, Bool}` -- queue-then-send hint. A driver-local flag with no
    /// kernel syscall; store-only against a tokio stream. Default false.
    ///
    /// OTP: `prim_inet:type_opt_1(delay_send)` -> `bool` (`prim_inet.erl:1778`).
    pub delay_send: bool,
    /// `{packet_size, N}` -- maximum packet body size for framed TCP receives.
    /// A non-zero limit is checked as soon as the framing header reveals the
    /// body length; line-oriented modes check the full line. Oversized packets
    /// fail with `emsgsize`. The default `exit_on_close` policy closes the
    /// descriptor; when it is false, further reads stay pending and writes
    /// remain live. Default 0 (unlimited).
    ///
    /// OTP: `prim_inet:type_opt_1(packet_size)` -> `uint` (`prim_inet.erl:1779`).
    pub packet_size: u32,
    /// `{header, N}` -- in *binary* mode, deliver the first `N` bytes of each
    /// payload as a leading byte-integer list and the remainder as a binary
    /// tail (`[B0, B1, .. | <<Rest>>]`). Applied on both the passive `recv`
    /// path and the active-mode reader, to the de-framed payload. A no-op in
    /// list mode (the whole payload is already a list) and when `N == 0`.
    ///
    /// OTP: `INET_LOPT_HEADER` (`inet_drv.c:896`); the split is implemented in
    /// `tcp_reply_binary_data` / `tcp_reply_data` / `inet_async_binary_data`
    /// (`inet_drv.c:2755`, `2774`, `3182`): `(mode == LIST || hsz > len)`
    /// delivers the whole payload as a list, else the first `hsz` bytes become a
    /// `STRING_CONS` prefix and `len-hsz` bytes the binary tail.
    pub header: u32,
    /// `{deliver, port | term}` -- message-shape selector. `term` (the default)
    /// delivers `{tcp, S, Data}`; `port` delivers `{S, {data, Data}}`.
    ///
    /// OTP: `INET_LOPT_DELIVER` (`prim_inet:enc_opt(deliver)`, `prim_inet.erl`);
    /// Zero selects port output; any nonzero raw word selects term output.
    /// Typed option setters publish only zero or one. Default `term`.
    pub deliver_term: i32,
    /// `{high_watermark, N}` -- send-queue high watermark. Store-only against a
    /// tokio stream (DREAM does not model the driver's busy-port flow control).
    /// Default 8192, matching the inet driver.
    ///
    /// OTP: `INET_LOPT_TCP_HIWTRMRK` (`inet_drv.c`); default `INET_HIGH_WATERMARK`.
    pub high_watermark: u32,
    /// `{low_watermark, N}` -- send-queue low watermark. Store-only; default
    /// 4096, matching the inet driver.
    ///
    /// OTP: `INET_LOPT_TCP_LOWTRMRK` (`inet_drv.c`); default `INET_LOW_WATERMARK`.
    pub low_watermark: u32,
    /// `{line_delimiter, Byte}` -- the byte character that terminates a
    /// `{packet, line}` frame. Default `\n` (0x0a), matching OTP's
    /// `TCP_PB_LINE` initial state (`inet_drv.c` `INET_LOPT_LINE_DELIM`
    /// default 0x0a). Updated by `setopts({line_delimiter, C})`.
    ///
    /// OTP: `erts/preloaded/src/prim_inet.erl:1776`
    /// `type_opt_1(line_delimiter) -> byte`.
    pub line_delimiter: u8,
    /// Original driver word for `{exit_on_close, Bool}`, with nonzero true.
    ///
    /// A connected TCP socket keeps the *live* value in
    /// [`SocketInner::exit_on_close`], where the read-half FIN handler consults
    /// it; this copy is the store for the socket kinds that have no read half
    /// (a datagram descriptor, a listener), which is where OTP still answers
    /// the option from its stored driver flag.
    ///
    /// OTP: `INET_LOPT_EXITONCLOSE`; default `true`.
    pub exit_on_close: i32,
    /// `{high_msgq_watermark, N}` -- the driver's *message-queue* high
    /// watermark, distinct from the send-queue `high_watermark`. Store-only:
    /// DREAM does not model the driver's busy-port flow control. Default 8192.
    ///
    /// OTP: `INET_LOPT_MSGQ_HIWTRMRK`.
    pub high_msgq_watermark: usize,
    /// `{low_msgq_watermark, N}` -- the message-queue low watermark.
    /// Store-only; default 4096.
    ///
    /// OTP: `INET_LOPT_MSGQ_LOWTRMRK`.
    pub low_msgq_watermark: usize,
    /// `{read_packets, N}` -- how many datagrams the driver reads per
    /// readiness event on a UDP descriptor. Store-only against the reader
    /// task's own loop. Default 5, matching the inet driver; answered only on
    /// a datagram descriptor, as OTP does.
    ///
    /// OTP: `INET_LOPT_READ_PACKETS`.
    pub read_packets: u32,
    /// `{show_econnreset, Bool}` -- whether an RST surfaces as
    /// `{error, econnreset}` rather than a plain close. Default false.
    ///
    /// OTP: `INET_LOPT_TCP_SHOW_ECONNRESET`; TCP-only.
    pub show_econnreset: bool,
    /// `{read_ahead, Bool}` -- whether the driver may read past the current
    /// packet. Store-only: DREAM's reader frames from its own buffer. Default
    /// true.
    ///
    /// OTP: `INET_LOPT_TCP_READ_AHEAD`; TCP-only.
    pub read_ahead: bool,
    /// `{user_timeout, N}` -- `TCP_USER_TIMEOUT` in milliseconds. Default 0
    /// (the host default, "use the system setting").
    ///
    /// OTP: `prim_inet:type_opt_1(user_timeout)`; TCP-only.
    pub user_timeout: u32,
    /// `{debug, Bool}` -- the driver's own trace flag, not `SO_DEBUG`.
    /// Store-only. Default false.
    ///
    /// OTP: `INET_LOPT_DEBUG`.
    pub debug: bool,
    /// `{nopush, Bool}` -- `TCP_NOPUSH` / `TCP_CORK`. Store-only against a
    /// tokio stream; default false.
    ///
    /// OTP: `prim_inet:type_opt_1(nopush)`; TCP-only.
    pub nopush: bool,
    /// `{send_timeout, N | infinity}` -- `None` is infinity. A connected socket
    /// keeps the live value in [`SocketState`], where the send path consults
    /// it; this copy is the listen-time store each accepted socket inherits,
    /// and the value a listener's own `getopts` answers.
    pub send_timeout_ms: Option<u64>,
    /// Original driver word for `{send_timeout_close, Bool}`, with nonzero true.
    pub send_timeout_close: i32,
}

impl Default for SoftOpts {
    fn default() -> Self {
        SoftOpts {
            namespace: None,
            // OTP's `gen_tcp` default is *list* mode: a socket opened without an
            // explicit `binary` / `{mode, binary}` option delivers byte-list
            // payloads. (`inet:getopts(L, [mode])` on a bare
            // `gen_tcp:listen(0, [])` returns `{mode, list}`.) Consumers that
            // want binaries pass `binary` explicitly (cowboy/ranch/Bandit all
            // do). ssh leaves the default and relies on list-mode for its
            // version-exchange banner read, so the default must be list to match.
            binary_mode: 0,
            packet: PacketMode::Size(0),
            buffer: 9216,
            buffer_explicit: false,
            priority: 0,
            priority_explicit: false,
            delay_send: false,
            packet_size: 0,
            header: 0,
            deliver_term: 1,
            high_watermark: 8192,
            low_watermark: 4096,
            // OTP inet_drv.c `INET_LOPT_LINE_DELIM` default is 0x0a (`\n`).
            line_delimiter: b'\n',
            exit_on_close: 1,
            high_msgq_watermark: 8192,
            low_msgq_watermark: 4096,
            read_packets: 5,
            show_econnreset: false,
            read_ahead: true,
            user_timeout: 0,
            debug: false,
            nopush: false,
            send_timeout_ms: None,
            send_timeout_close: 0,
        }
    }
}

/// Resource state for a connected TCP socket.
///
/// The inner halves are wrapped in an `Arc<Mutex<...>>` for the same reason as
/// `ListenerState`: BIF callers clone the `Arc` to bridge the `with_value`
/// closure boundary.
///
/// `owner` is the controlling process pid -- the target of active-mode socket
/// messages. It is set at construction (the accepting/connecting process,
/// when known) and re-targeted by `gen_tcp:controlling_process/2`.
///
/// OTP: `gen_tcp:connect/3` and `gen_tcp:accept/1` both return an opaque
/// socket handle. `lib/kernel/src/gen_tcp.erl`.
pub struct SocketState {
    /// Shared, async-lockable socket halves. Cheap to clone (clones the inner
    /// `Arc`s); each half is reached and locked independently.
    inner: SocketInner,
    /// The controlling process pid (target of active-mode messages).
    ///
    /// `None` until a controlling process is assigned. `controlling_process/2`
    /// sets it. A `std::sync::Mutex` (not tokio's) so it is readable/writable
    /// synchronously from inside a `Resource::with_value` closure.
    owner: std::sync::Mutex<Option<Pid>>,
    /// The active-mode delivery registration id in
    /// `dreamvm_resources::socket_delivery`, once a reader task has been armed.
    ///
    /// `None` until the first `setopts({active, _})` with a known owner spawns
    /// the reader and registers the socket. Subsequent `setopts` re-arm by id;
    /// `controlling_process/2` re-targets the owner by id. A `std::sync::Mutex`
    /// so it is mutable from inside a `Resource::with_value` closure.
    delivery_id: std::sync::Mutex<Option<u64>>,
    /// Write timeout for `gen_tcp:send/2`, set by `inet:setopts({send_timeout, N})`.
    ///
    /// `None` means no timeout (indefinite, the default). `Some(ms)` races the
    /// write against a tokio timeout; on expiry the BIF returns `{error, timeout}`.
    /// If `send_timeout_close` is also set the socket is closed on timeout.
    ///
    /// OTP: `inet_drv.c` `tcp_inet_ctl(INET_REQ_SETOPTS)` stores `send_timeout`
    /// in `tcp_descriptor.send_timeout`; `tcp_send_or_shutdown` checks it before
    /// each write syscall.
    pub(crate) send_timeout_ms: std::sync::Mutex<Option<u64>>,
    /// Whether to close the socket on `send_timeout` expiry.
    ///
    /// OTP: `inet:setopts({send_timeout_close, true})`. When true, the socket
    /// is closed (not just the BIF returning `{error, timeout}`) so the
    /// connection is definitively torn down after a send stall.
    pub(crate) send_timeout_close: std::sync::Mutex<i32>,
    /// Inet-driver userspace options rather than kernel `setsockopt` values.
    /// DREAM applies framing, mode, header, line-delimiter, and packet-size
    /// behavior from this state. Options without a Tokio equivalent, such as
    /// `delay_send`, still retain their OTP round-trip value. Real consumers
    /// (ranch/cowboy/Thousand Island) both rely on the behavior and inspect the
    /// values through `getopts`.
    ///
    /// See [`SoftOpts`] for per-field OTP citations.
    pub(crate) soft_opts: std::sync::Mutex<SoftOpts>,
    // NOTE: `exit_on_close` lives in `SocketInner` (an `Arc<AtomicI32>`)
    // because `spawn_socket_reader` and `socket_recv` only receive a
    // `SocketInner` clone and need to check it at EOF time without a
    // separate channel back to `SocketState`.
}

impl SocketState {
    pub(crate) fn classic_backend_module(&self) -> Option<&'static str> {
        match self.inner.local_addr.as_ref() {
            Some(Endpoint::Inet(std::net::SocketAddr::V4(_))) => Some("inet_tcp"),
            Some(Endpoint::Inet(std::net::SocketAddr::V6(_))) => Some("inet6_tcp"),
            Some(Endpoint::Unix(_)) => Some("local_tcp"),
            None => None,
        }
    }

    pub(crate) fn with_classic_activity(
        mut self,
        source: dreamvm_resources::port_profile::PortActivitySource,
    ) -> Self {
        assert!(
            self.inner.port_activity.is_none(),
            "one classic socket receives its canonical activity source once"
        );
        self.inner.port_activity = Some(source);
        self
    }
    pub(crate) fn classic_activity(
        &self,
    ) -> Option<&dreamvm_resources::port_profile::PortActivitySource> {
        self.inner.port_activity.as_ref()
    }

    /// Wrap a connected stream ([`AcceptedStream`]) in `SocketState`, splitting
    /// it into read/write halves and recording the initial owning pid.
    ///
    /// `owner` is the process that created the socket (the `accept`ing or
    /// `connect`ing process), captured from the scheduler slot at BIF entry. It
    /// seeds the owner so the owner-EOL sweep can release the fd if that process
    /// exits before any `controlling_process/2` handoff. `controlling_process/2`
    /// later re-targets it through the internal owner update. `None` is used for
    /// off-slot construction (unit tests), which the sweep never runs against.
    ///
    /// Fails with the OS error (`EMFILE` at the descriptor limit) when the
    /// option-handle dup cannot be made, so accept and connect answer
    /// `{error, emfile}` as OTP does instead of panicking.
    pub(crate) fn new(
        stream: AcceptedStream,
        owner: Option<Pid>,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> std::io::Result<Self> {
        let stream = match stream {
            AcceptedStream::External(io) => {
                return Ok(Self::from_external(io, owner, io_accounting));
            }
            stream => stream,
        };
        // Cache addresses before splitting the stream. Both calls are sync
        // (getsockname / getpeername on the fd) and succeed on a connected
        // socket. On rare OS error, store None; the BIF will return {error, closed}.
        // Dup the underlying fd before splitting so we retain a handle for
        // synchronous socket-option reads/writes via socket2::SockRef.
        let socket_fd = Arc::new(SocketDescriptor::Owned(
            stream
                .owned_fd()
                .expect("ordinary stream owns its descriptor")
                .try_clone_to_owned()?,
        ));
        Ok(Self::with_descriptor(
            stream,
            owner,
            io_accounting,
            socket_fd,
        ))
    }

    pub(crate) fn from_external(
        stream: Arc<crate::socket_descriptor::ClassicExternalSocket>,
        owner: Option<Pid>,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        let descriptor = Arc::new(SocketDescriptor::External(Arc::clone(&stream)));
        Self::with_descriptor(
            AcceptedStream::External(stream),
            owner,
            io_accounting,
            descriptor,
        )
    }

    pub(crate) fn from_registered(
        stream: Arc<tokio::io::unix::AsyncFd<socket2::Socket>>,
        owner: Option<Pid>,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        let descriptor = Arc::new(SocketDescriptor::Registered(Arc::clone(&stream)));
        Self::with_descriptor(
            AcceptedStream::Registered(stream),
            owner,
            io_accounting,
            descriptor,
        )
    }

    fn with_descriptor(
        stream: AcceptedStream,
        owner: Option<Pid>,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
        socket_fd: Arc<SocketDescriptor>,
    ) -> Self {
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (read_half, write_half, peer_addr, local_addr) = match stream {
            AcceptedStream::Tcp(stream) => {
                let peer = stream.peer_addr().ok().map(Endpoint::Inet);
                let local = stream.local_addr().ok().map(Endpoint::Inet);
                let (r, w) = stream.into_split();
                (OwnedReadHalf::Tcp(r), OwnedWriteHalf::tcp(w), peer, local)
            }
            AcceptedStream::Unix(stream) => {
                let peer = stream
                    .peer_addr()
                    .ok()
                    .map(|a| Endpoint::Unix(unix_addr_path(&a)));
                let local = stream
                    .local_addr()
                    .ok()
                    .map(|a| Endpoint::Unix(unix_addr_path(&a)));
                let (r, w) = stream.into_split();
                (OwnedReadHalf::Unix(r), OwnedWriteHalf::unix(w), peer, local)
            }
            AcceptedStream::External(stream) => {
                let peer = stream
                    .descriptor()
                    .address(true)
                    .ok()
                    .and_then(socket2_endpoint);
                let local = stream
                    .descriptor()
                    .address(false)
                    .ok()
                    .and_then(socket2_endpoint);
                (
                    OwnedReadHalf::External(Arc::clone(&stream)),
                    OwnedWriteHalf(Some(WriteHalfKind::External(stream))),
                    peer,
                    local,
                )
            }
            AcceptedStream::Registered(stream) => {
                let peer = stream.get_ref().peer_addr().ok().and_then(socket2_endpoint);
                let local = stream
                    .get_ref()
                    .local_addr()
                    .ok()
                    .and_then(socket2_endpoint);
                (
                    OwnedReadHalf::Registered(Arc::clone(&stream)),
                    OwnedWriteHalf(Some(WriteHalfKind::Registered(stream, Arc::clone(&closed)))),
                    peer,
                    local,
                )
            }
        };
        Self {
            inner: SocketInner {
                passive_receive: Default::default(),
                option_callback: Arc::new(std::sync::Mutex::new(())),
                allocation_context: dreamvm_alloc::capture_context()
                    .map(|context| context.with_category(dreamvm_alloc::AllocationCategory::Other)),
                port_activity: None,
                read_half: Arc::new(TokioMutex::new(Some(read_half))),
                read_handoff: Arc::new(tokio::sync::Notify::new()),
                write_half: Arc::new(TokioMutex::new(Some(write_half))),
                shutdown: Arc::new(tokio::sync::Notify::new()),
                discard_output: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                closed,
                socket_fd,
                peer_addr,
                local_addr,
                // Default true: on EOF close fully, matching OTP `exitf = 1`.
                // OTP: `inet_drv.c:10904` `desc->exitf = 1` in `tcp_inet_init`.
                exit_on_close: Arc::new(std::sync::atomic::AtomicI32::new(1)),
                show_econnreset: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                io_terminal: Arc::new(std::sync::Mutex::new(IoTerminal::default())),
                recv_buf: Arc::new(TokioMutex::new(Vec::new())),
                active_transition: Arc::default(),
                // Start expecting a start-line (OTP statep == 0).
                http_state: Arc::new(std::sync::atomic::AtomicU8::new(0)),
                // Default raw, mirroring SoftOpts::default().packet.
                packet_mode: Arc::new(std::sync::Mutex::new(PacketMode::Size(0))),
                header: Arc::new(std::sync::atomic::AtomicU32::new(0)),
                deliver_term: Arc::new(std::sync::atomic::AtomicI32::new(1)),
                // Default list, mirroring SoftOpts::default().binary_mode (OTP
                // gen_tcp defaults to list mode; `binary` flips it true).
                binary_mode: Arc::new(std::sync::atomic::AtomicI32::new(0)),
                // Default '\n', mirroring SoftOpts::default().line_delimiter.
                line_delimiter: Arc::new(std::sync::atomic::AtomicU8::new(b'\n')),
                packet_size: Arc::new(std::sync::atomic::AtomicU32::new(0)),
                stats: Arc::new(SocketStats::new(io_accounting)),
                // Passive until the first active arm sets the budget from the
                // requested ActiveMode.
                active_budget: Arc::new(std::sync::atomic::AtomicI64::new(0)),
                rearm: Arc::new(tokio::sync::Notify::new()),
            },
            owner: std::sync::Mutex::new(owner),
            delivery_id: std::sync::Mutex::new(None),
            send_timeout_ms: std::sync::Mutex::new(None),
            send_timeout_close: std::sync::Mutex::new(0),
            soft_opts: std::sync::Mutex::new(SoftOpts::default()),
        }
    }

    /// Replace the whole soft-option set on a freshly-created socket, honouring
    /// the full open-time option list (`{mode, _}`, `{packet, _}`, `{header, _}`,
    /// ...) passed to `gen_tcp:connect/3,4` -- or inherited from the listen
    /// socket by `accept`.
    ///
    /// OTP applies the open-time option list to the new descriptor before any
    /// data flows; DREAM's `connect`/`accept` create the `SocketState` with the
    /// defaults (list mode, raw packet, matching `gen_tcp`) and then call this to
    /// seed the open-time set. Required for real consumers: `inets` opens its
    /// httpc client and httpd acceptor sockets with `binary` at connect/listen
    /// time (`http_transport:connect/4`, `lib/inets/.../http_transport.erl:70`)
    /// and `ranch`/`cowboy` open the listen socket with `{packet, _}`; neither
    /// re-sets those via a later `setopts`, so a dropped open-time option makes
    /// the socket misparse the stream.
    ///
    /// Routes through [`Self::update_soft_opts`] so the `soft_opts` store and the
    /// reader-visible mirrors (`packet_mode`, `binary_mode`, `header`) stay in
    /// lock-step.
    pub(crate) fn set_soft_opts(&self, opts: SoftOpts) {
        // Three of the stored options also drive live behaviour on a connected
        // socket -- the send path reads `send_timeout`, the FIN handler reads
        // `exit_on_close` -- so installing an inherited store must seed those
        // too. Without this an accepted socket answered the listener's stored
        // values but behaved as if they were the defaults.
        self.set_send_timeout_ms(opts.send_timeout_ms);
        self.set_send_timeout_close(opts.send_timeout_close);
        self.set_exit_on_close(opts.exit_on_close);
        self.update_soft_opts(|so| *so = opts);
    }

    /// Borrow the handles for synchronous observations inside the resource loan.
    pub(crate) fn inner(&self) -> &SocketInner {
        &self.inner
    }

    /// Clone the inner socket handles so the caller can drive async operations
    /// outside a `Resource::with_value` closure boundary. The clone shares the
    /// same underlying halves (clones the inner `Arc`s).
    pub(crate) fn clone_inner(&self) -> SocketInner {
        self.inner.clone()
    }

    /// Return the current controlling process pid, if one has been assigned.
    pub(crate) fn owner(&self) -> Option<Pid> {
        self.owner.lock().expect("owner mutex poisoned").clone()
    }

    /// Set the controlling process pid (the target of active-mode messages).
    ///
    /// Called by `gen_tcp:controlling_process/2` to re-target ownership.
    pub(crate) fn set_owner(&self, pid: Pid) {
        *self.owner.lock().expect("owner mutex poisoned") = Some(pid);
    }

    /// Return the active-mode delivery registration id, if a reader is armed.
    pub(crate) fn delivery_id(&self) -> Option<u64> {
        *self.delivery_id.lock().expect("delivery_id mutex poisoned")
    }

    /// Record the active-mode delivery registration id (first arming only).
    pub(crate) fn set_delivery_id(&self, id: u64) {
        *self.delivery_id.lock().expect("delivery_id mutex poisoned") = Some(id);
    }

    /// Return the send timeout in milliseconds, if set.
    pub(crate) fn send_timeout_ms(&self) -> Option<u64> {
        *self
            .send_timeout_ms
            .lock()
            .expect("send_timeout_ms mutex poisoned")
    }

    /// Set the send timeout in milliseconds. `None` clears it (no timeout).
    pub(crate) fn set_send_timeout_ms(&self, ms: Option<u64>) {
        *self
            .send_timeout_ms
            .lock()
            .expect("send_timeout_ms mutex poisoned") = ms;
    }

    /// Return whether the socket should be closed on send timeout.
    pub(crate) fn send_timeout_close(&self) -> bool {
        self.send_timeout_close_word() != 0
    }

    /// Read the original driver word without normalizing its boolean policy.
    pub(crate) fn send_timeout_close_word(&self) -> i32 {
        *self
            .send_timeout_close
            .lock()
            .expect("send_timeout_close mutex poisoned")
    }

    /// Set the send_timeout_close flag.
    pub(crate) fn set_send_timeout_close(&self, val: i32) {
        *self
            .send_timeout_close
            .lock()
            .expect("send_timeout_close mutex poisoned") = val;
    }

    /// Return a clone of the current soft inet-driver options.
    pub(crate) fn soft_opts(&self) -> SoftOpts {
        self.soft_opts
            .lock()
            .expect("soft_opts mutex poisoned")
            .clone()
    }

    /// Apply a mutation to the stored soft inet-driver options.
    ///
    /// Mirrors the resulting `packet` mode, `binary | list` mode,
    /// `{header, N}`, `{packet_size, N}`, and `{show_econnreset, Bool}` into the
    /// shared reader state so the active-mode
    /// reader task observes a mid-stream `setopts({packet, _})` /
    /// `setopts({mode, _})` / `setopts({header, _})` on its next frame. The
    /// copies are kept in lock-step here (the single write point), so the reader
    /// never sees a stale mode.
    pub(crate) fn update_soft_opts(&self, f: impl FnOnce(&mut SoftOpts)) {
        let mut opts = self.soft_opts.lock().expect("soft_opts mutex poisoned");
        f(&mut opts);
        *self
            .inner
            .packet_mode
            .lock()
            .expect("packet_mode mutex poisoned") = opts.packet.clone();
        self.inner
            .binary_mode
            .store(opts.binary_mode, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .header
            .store(opts.header, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .deliver_term
            .store(opts.deliver_term, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .line_delimiter
            .store(opts.line_delimiter, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .packet_size
            .store(opts.packet_size, std::sync::atomic::Ordering::Relaxed);
        self.inner
            .show_econnreset
            .store(opts.show_econnreset, std::sync::atomic::Ordering::Relaxed);
    }

    /// Set the `exit_on_close` flag.
    ///
    /// OTP: set via `INET_LOPT_EXITONCLOSE` in `inet_set_opts`
    /// (`erts/emulator/drivers/common/inet_drv.c:7009`).
    pub(crate) fn set_exit_on_close(&self, val: i32) {
        self.inner
            .exit_on_close
            .store(val, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Spawn a tokio reader task that pumps the socket's read half into the
/// active-mode delivery channel.
///
/// ## No mutex held across `.await`
///
/// The read half lives behind `Arc<tokio::sync::Mutex<Option<OwnedReadHalf>>>`.
/// At task start the task acquires the tokio lock *once*, takes the read half
/// out of the `Option`, and then releases the lock. From that point on the task
/// owns the read half directly and loops with `tokio::select!` over
/// `shutdown.notified()` vs `read_half.read()` -- no mutex is held across any
/// `.await` in the loop. This avoids the blocking-inside-async antipattern that
/// the original `lock().await` held-across-`select!` posed.
///
/// `socket_close` signals `shutdown.notify_waiters()`. Terminal read transitions
/// share that wake after recording their durable I/O state. The active reader
/// exits through that state, while an explicit-close waiter re-arms after a
/// terminal-only wake. The reader drops the read half when it exits. The write
/// half drops when the last `Arc` clone of `SocketInner` releases after the
/// resource table entry is removed.
///
/// Using the read half (not a full duplex lock) means a concurrent `send` on
/// the write half is never blocked by this reader. In active mode
/// the reader has exclusive ownership of the read half; `socket_recv` is only
/// called in passive mode (mutually exclusive with the reader task).
///
/// OTP analogue: the inet driver's `tcp_inet_input` read callback that, in
/// active mode, posts `{tcp, S, Data}` / `{tcp_closed, S}` to the owner
/// (`erts/emulator/drivers/common/inet_drv.c`).
/// Translate an [`ActiveMode`] into the reader's framing-budget sentinel:
/// `Passive` -> `0` (buffer raw), `Once` -> `1`, `Multi(n)` -> `n`, `True` ->
/// `-1` (unlimited). See [`SocketInner::active_budget`].
pub(crate) fn active_budget_for(mode: dreamvm_resources::socket_delivery::ActiveMode) -> i64 {
    use dreamvm_resources::socket_delivery::ActiveMode;
    match mode {
        ActiveMode::Passive => 0,
        ActiveMode::Once => 1,
        ActiveMode::Multi(n) => i64::from(n),
        ActiveMode::True => -1,
        ActiveMode::DriverWord(word) => {
            if word == 0 {
                0
            } else {
                -1
            }
        }
    }
}

impl SocketInner {
    // inet_drv's prebound close withdraws selection without changing the
    // connected descriptor state. Passive reads may end while its external
    // socket still admits writes; owned sockets retain exit_on_close policy.
    fn closes_on_read_error(&self) -> bool {
        self.exit_on_close
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0
            && !matches!(self.socket_fd.as_ref(), SocketDescriptor::External(_))
    }

    fn read_is_terminal(&self) -> bool {
        let terminal = self
            .io_terminal
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        terminal.read_closed || terminal.read_half_closed || terminal.packet_read_disabled
    }

    fn preflight_io(&self, direction: IoDirection) -> Result<(), std::io::Error> {
        let mut terminal = self
            .io_terminal
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let delayed = match direction {
            IoDirection::Read => terminal.delayed_read.take(),
            IoDirection::Write if terminal.write_closed => terminal.delayed_write.take(),
            IoDirection::Write => None,
        };
        if let Some(reason) = delayed {
            return Err(reason.into_error());
        }
        if direction == IoDirection::Read && terminal.read_half_closed && !terminal.read_closed {
            return Err(TerminalReason::Closed.into_error());
        }
        let closed = match direction {
            IoDirection::Read => terminal.read_closed,
            IoDirection::Write => terminal.write_closed,
        };
        if closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "socket is not connected",
            ));
        }
        Ok(())
    }

    /// Normalize and serialize a reset-like I/O failure.
    ///
    /// The returned boolean says whether this error went through the terminal
    /// state machine. Non-reset errors retain their original errno and let the
    /// caller use its existing error path.
    fn finish_io_error(
        &self,
        direction: IoDirection,
        error: std::io::Error,
        delivery: IoErrorDelivery,
    ) -> (std::io::Error, bool) {
        let (result, newly_terminal, shutdown) = {
            let mut terminal = self
                .io_terminal
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let already_closed = match direction {
                IoDirection::Read => terminal.read_closed || terminal.read_half_closed,
                IoDirection::Write => terminal.write_closed,
            };
            if already_closed {
                if delivery == IoErrorDelivery::PassiveCurrent {
                    let delayed = match direction {
                        IoDirection::Read => terminal.delayed_read.take(),
                        IoDirection::Write => terminal.delayed_write.take(),
                    };
                    if let Some(reason) = delayed {
                        return (reason.into_error(), true);
                    }
                }
                return if direction == IoDirection::Read
                    && terminal.read_half_closed
                    && !terminal.read_closed
                {
                    (TerminalReason::Closed.into_error(), true)
                } else {
                    (
                        std::io::Error::new(
                            std::io::ErrorKind::NotConnected,
                            "socket is not connected",
                        ),
                        true,
                    )
                };
            }

            let Some(normalized) = normalized_terminal(
                direction,
                error.kind(),
                terminal.shutdown_wr_done,
                cfg!(windows),
            ) else {
                return (error, false);
            };

            let reason = if normalized == NormalizedTerminal::Reset
                && self
                    .show_econnreset
                    .load(std::sync::atomic::Ordering::Relaxed)
            {
                TerminalReason::ConnectionReset
            } else {
                TerminalReason::Closed
            };
            let exit_on_close = self.closes_on_read_error();

            match direction {
                IoDirection::Read => {
                    terminal.read_closed = exit_on_close;
                    terminal.read_half_closed = !exit_on_close;
                    terminal.write_closed = exit_on_close;
                    if reason == TerminalReason::Closed {
                        terminal.delayed_write = Some(TerminalReason::Closed);
                    }
                    if delivery == IoErrorDelivery::ActiveReader {
                        if self.active_budget.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                            terminal.active_notice = Some(reason);
                        } else {
                            terminal.delayed_read = Some(reason);
                        }
                    }
                    (
                        reason.into_error(),
                        true,
                        if exit_on_close {
                            std::net::Shutdown::Both
                        } else {
                            std::net::Shutdown::Read
                        },
                    )
                }
                IoDirection::Write => {
                    let active = self.active_budget.load(std::sync::atomic::Ordering::SeqCst) != 0;
                    if active || !matches!(self.socket_fd.as_ref(), SocketDescriptor::External(_)) {
                        terminal.read_closed = true;
                        terminal.write_closed = true;
                        if active {
                            terminal.active_notice = Some(reason);
                        } else {
                            terminal.delayed_read = Some(reason);
                        }
                    }
                    // A passive prebound driver stays connected after its
                    // write error. Its next operation asks the same kernel
                    // descriptor again, without consuming a synthetic close.
                    (reason.into_error(), true, std::net::Shutdown::Both)
                }
            }
        };

        if newly_terminal {
            let _ = self.socket_fd.shutdown_terminal(shutdown);
            self.shutdown.notify_waiters();
        }
        (result, true)
    }

    /// Serialize an oversized framed packet before waking waiters or releasing
    /// either socket half.
    ///
    /// OTP routes `tcp_remain` packet failures through `tcp_recv_error` with
    /// `EMSGSIZE` (`inet_drv.c:13084-13085`, `13141-13142`). That transition
    /// closes the full descriptor when `exit_on_close` is true and only the
    /// read side when it is false. Active delivery publishes the error before
    /// the close notification (`inet_drv.c:12782-12799`).
    fn finish_packet_too_large(&self, delivery: IoErrorDelivery) -> std::io::Error {
        let (result, shutdown) = {
            let mut terminal = self
                .io_terminal
                .lock()
                .unwrap_or_else(|error| error.into_inner());

            if terminal.read_closed || terminal.read_half_closed {
                if delivery == IoErrorDelivery::PassiveCurrent
                    && let Some(reason) = terminal.delayed_read.take()
                {
                    return reason.into_error();
                }
                return if terminal.read_half_closed && !terminal.read_closed {
                    TerminalReason::Closed.into_error()
                } else {
                    std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is not connected")
                };
            }

            let exit_on_close = self.closes_on_read_error();
            terminal.read_closed = exit_on_close;
            terminal.read_half_closed = false;
            terminal.packet_read_disabled = !exit_on_close;
            terminal.write_closed = exit_on_close;
            if delivery == IoErrorDelivery::ActiveReader {
                if self.active_budget.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                    terminal.active_notice = Some(TerminalReason::PacketTooLarge);
                } else {
                    terminal.delayed_read = Some(TerminalReason::PacketTooLarge);
                }
            }

            (
                TerminalReason::PacketTooLarge.into_error(),
                if exit_on_close {
                    std::net::Shutdown::Both
                } else {
                    std::net::Shutdown::Read
                },
            )
        };

        let _ = self.socket_fd.shutdown_terminal(shutdown);
        self.shutdown.notify_waiters();
        result
    }

    /// Serialize an orderly peer EOF with reset/error terminal transitions.
    ///
    /// A passive receive either returns `closed` immediately or, when it has
    /// already collected raw bytes, leaves one delayed `closed` result. The
    /// background reader publishes a close only while it still has active
    /// delivery budget. `{active, once}` and `{active, N}` readers whose budget
    /// reached zero retain the result for the next passive receive instead.
    fn finish_peer_eof(&self, delivery: PeerEofDelivery) -> std::io::Error {
        let (result, shutdown) = {
            let mut terminal = self
                .io_terminal
                .lock()
                .unwrap_or_else(|error| error.into_inner());

            if terminal.read_closed || terminal.read_half_closed {
                if delivery == PeerEofDelivery::PassiveCurrent
                    && let Some(reason) = terminal.delayed_read.take()
                {
                    return reason.into_error();
                }
                return if terminal.read_half_closed && !terminal.read_closed {
                    TerminalReason::Closed.into_error()
                } else {
                    std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is not connected")
                };
            }

            let exit_on_close = self.closes_on_read_error();
            terminal.read_half_closed = true;
            terminal.delayed_write = Some(TerminalReason::Closed);
            if exit_on_close {
                terminal.read_closed = true;
                terminal.write_closed = true;
            }

            match delivery {
                PeerEofDelivery::PassiveCurrent => {}
                PeerEofDelivery::PassiveAfterData => {
                    if exit_on_close {
                        terminal.delayed_read = Some(TerminalReason::Closed);
                    }
                }
                PeerEofDelivery::ActiveReader => {
                    if self.active_budget.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                        terminal.active_notice = Some(TerminalReason::Closed);
                    } else if exit_on_close {
                        terminal.delayed_read = Some(TerminalReason::Closed);
                    }
                }
            }

            (
                TerminalReason::Closed.into_error(),
                if exit_on_close {
                    std::net::Shutdown::Both
                } else {
                    std::net::Shutdown::Read
                },
            )
        };

        let _ = self.socket_fd.shutdown_terminal(shutdown);
        self.shutdown.notify_waiters();
        result
    }

    fn claim_active_terminal_notice(&self) -> Option<TerminalReason> {
        self.io_terminal
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active_notice
            .take()
    }

    /// Set the reader's framing budget from `mode` and poke the reader to
    /// re-frame any raw remainder already buffered in `recv_buf` under the
    /// now-current packet/mode options. Called on every active-mode arm
    /// (`setopts`/`connect`). See [`SocketInner::active_budget`] and
    /// [`SocketInner::rearm`].
    pub(crate) fn arm_budget(&self, mode: dreamvm_resources::socket_delivery::ActiveMode) {
        self.active_budget
            .store(active_budget_for(mode), std::sync::atomic::Ordering::SeqCst);
        self.rearm.notify_one();
    }

    /// Force the active reader passive and wait until it returns the read half.
    ///
    /// `controlling_process/2` uses this as its provider-side cutoff. Once the
    /// returned future completes, the reader can no longer publish an
    /// old-owner delivery; bytes observed across the transition remain in the
    /// shared framing buffer for a later re-arm.
    pub(crate) async fn quiesce_active_reader(&self) -> Result<(), ()> {
        self.arm_budget(dreamvm_resources::socket_delivery::ActiveMode::Passive);
        match passive_read_half(self).await {
            Ok(guard) => {
                drop(guard);
                Ok(())
            }
            Err(_) => Err(()),
        }
    }
}

async fn admit_active_reader_work(
    inner: &SocketInner,
) -> Option<Option<Arc<dreamvm_resources::port_profile::PortActivityToken>>> {
    let Some(source) = inner.port_activity.as_ref() else {
        return Some(None);
    };
    let stopped = inner.shutdown.notified();
    tokio::pin!(stopped);
    stopped.as_mut().enable();
    if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    let token = tokio::select! {
        biased;
        () = &mut stopped => return None,
        token = source.reserve_reader() => token?,
    };
    let _ = token.activate();
    Some(Some(token))
}

fn publish_active_terminal(
    inner: &SocketInner,
    tx: &std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
) -> bool {
    let Some(reason) = inner.claim_active_terminal_notice() else {
        return false;
    };
    let message = match reason {
        TerminalReason::Closed => dreamvm_resources::socket_delivery::SocketMessage::Closed,
        TerminalReason::ConnectionReset => {
            dreamvm_resources::socket_delivery::SocketMessage::ErrorThenClosed(
                "econnreset".to_string(),
            )
        }
        TerminalReason::PacketTooLarge => {
            dreamvm_resources::socket_delivery::SocketMessage::ErrorThenClosed(
                "emsgsize".to_string(),
            )
        }
    };
    let _ = tx.send(message);
    true
}

// Poll and retire the original reader under its socket admission account.
// Pinning the original future provides safe projection and cancellation Drop.
struct AccountedSocketReader<F> {
    future: Option<Pin<Box<F>>>,
    context: Option<dreamvm_alloc::AccountingContext>,
}

impl<F: std::future::Future> std::future::Future for AccountedSocketReader<F> {
    type Output = F::Output;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let _scope = this
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        this.future
            .as_mut()
            .expect("original socket reader remains until retirement")
            .as_mut()
            .poll(cx)
    }
}

impl<F> Drop for AccountedSocketReader<F> {
    fn drop(&mut self) {
        let _scope = self
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        drop(self.future.take());
    }
}

pub fn spawn_socket_reader(
    inner: SocketInner,
    tx: std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
    waker: dreamvm_resources::socket_delivery::SocketDeliveryWaker,
    handle: &tokio::runtime::Handle,
) {
    use dreamvm_resources::socket_delivery::SocketMessage;
    use tokio::io::AsyncReadExt;

    let shutdown = Arc::clone(&inner.shutdown);
    let context = inner.allocation_context.clone();
    let _scope = context
        .as_ref()
        .map(dreamvm_alloc::AccountingContext::enter);
    handle.spawn(AccountedSocketReader {
        context: context.clone(),
        future: Some(Box::pin(async move {
        // Take the read half out of the Option under a single lock acquisition.
        // After this the mutex is released and the loop runs lock-free.
        let mut reader_half: Option<OwnedReadHalf> = {
            let mut guard = inner.read_half.lock().await;
            match guard.take() {
                Some(rh) => Some(rh),
                None => return, // read half already taken (socket closed before reader started)
            }
        };

        let rearm = Arc::clone(&inner.rearm);
        let mut buf = dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Binary, || vec![0u8; 4096]);
        'reader: loop {
            // `{active, once | N}` becomes passive as soon as its framing
            // credit reaches zero. Return the read half before parking so an
            // immediate passive recv cannot mistake reader ownership for a
            // closed descriptor. This task stays alive and takes the same half
            // back when setopts re-arms it; no replacement reader is spawned.
            if inner
                .active_budget
                .load(std::sync::atomic::Ordering::SeqCst)
                == 0
            {
                let owned = reader_half
                    .take()
                    .expect("active reader must own the read half before handoff");
                {
                    let mut guard = inner.read_half.lock().await;
                    debug_assert!(guard.is_none(), "read half has two owners");
                    *guard = Some(owned);
                }
                inner.read_handoff.notify_waiters();

                loop {
                    let rearmed = rearm.notified();
                    tokio::pin!(rearmed);
                    rearmed.as_mut().enable();
                    let stopped = shutdown.notified();
                    tokio::pin!(stopped);
                    stopped.as_mut().enable();

                    if inner.closed.load(std::sync::atomic::Ordering::Acquire)
                        || inner.read_is_terminal()
                    {
                        break 'reader;
                    }
                    if inner
                        .active_budget
                        .load(std::sync::atomic::Ordering::SeqCst)
                        != 0
                    {
                        let mut guard = inner.read_half.lock().await;
                        if inner.closed.load(std::sync::atomic::Ordering::Acquire)
                            || inner.read_is_terminal()
                        {
                            break 'reader;
                        }
                        let Some(owned) = guard.take() else {
                            // Production creates one delivery reader per
                            // socket. Seeing no half after acquiring the lock
                            // means another reader already owns it, so this
                            // task must exit rather than duplicate reads.
                            break 'reader;
                        };
                        reader_half = Some(owned);
                        inner.read_handoff.notify_waiters();
                        break;
                    }

                    tokio::select! {
                        biased;
                        () = &mut stopped => break 'reader,
                        _ = &mut rearmed => {}
                    }
                }

                // The re-arm notification was consumed while this task was
                // parked. Re-frame any raw remainder now, before waiting for
                // fresh network bytes, preserving the established ssh-critical
                // active reactivation behavior.
                let outcome = drain_active_frames_locked(&inner, &[], &tx).await;
                if outcome.packet_error {
                    inner.finish_packet_too_large(IoErrorDelivery::ActiveReader);
                    let _ = publish_active_terminal(&inner, &tx);
                    waker.wake();
                    if inner
                        .exit_on_close
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != 0
                    {
                        let _ = inner.write_half.lock().await.take();
                    }
                    break 'reader;
                }
                if !outcome.alive {
                    break 'reader;
                }
                if outcome.delivered {
                    waker.wake();
                }
                if inner
                    .active_budget
                    .load(std::sync::atomic::Ordering::SeqCst)
                    == 0
                {
                    continue 'reader;
                }
            }

            // Race one read against the shutdown notify and the re-arm poke.
            // Neither branch holds a mutex: the read half is owned directly by
            // this task. A re-arm (an owner `setopts({active, _})` that may also
            // have changed the packet/mode options) re-drains the raw remainder
            // already in `recv_buf` under the now-current options without waiting
            // for fresh bytes -- essential for the ssh handshake, where the
            // client's KEXINIT is already buffered and no new bytes arrive until
            // the server responds.
            // Arm the close broadcast, then read the durable flag: unlike the
            // `notify_one` this used to be, `notify_waiters` stores no permit
            // for a close that fired while this loop was between iterations,
            // so the flag is what carries it. See `SocketInner::closed`.
            let closed = shutdown.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if inner.read_is_terminal() {
                let Some(_activity) = admit_active_reader_work(&inner).await else {
                    break;
                };
                if publish_active_terminal(&inner, &tx) {
                    waker.wake();
                    break;
                }
            }
            if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            let read_result = tokio::select! {
                biased;
                () = &mut closed => {
                    // Directional read shutdown only wakes the original reader.
                    // It must observe host EOF through the ordinary read path;
                    // a wake alone has no terminal notice to publish.
                    if !inner.closed.load(std::sync::atomic::Ordering::Acquire)
                        && !inner.read_is_terminal()
                    {
                        continue;
                    }
                    let Some(_activity) = admit_active_reader_work(&inner).await else { break; };
                    if publish_active_terminal(&inner, &tx) {
                        waker.wake();
                    }
                    break;
                },
                _ = rearm.notified() => {
                    let Some(_activity) = admit_active_reader_work(&inner).await else { break; };
                    let outcome = drain_active_frames_locked(&inner, &[], &tx).await;
                    if outcome.packet_error {
                        inner.finish_packet_too_large(IoErrorDelivery::ActiveReader);
                        let _ = publish_active_terminal(&inner, &tx);
                        waker.wake();
                        if inner.exit_on_close.load(std::sync::atomic::Ordering::Relaxed) != 0 {
                            let _ = inner.write_half.lock().await.take();
                        }
                        break;
                    }
                    if !outcome.alive {
                        break; // receiver dropped: socket deregistered.
                    }
                    if outcome.delivered {
                        waker.wake();
                    }
                    continue;
                }
                r = reader_half
                    .as_mut()
                    .expect("armed reader must own the read half")
                    .read(&mut buf) => r,
            };
            let Some(_activity) = admit_active_reader_work(&inner).await else {
                break;
            };
            match read_result {
                Ok(0) => {
                    inner.finish_peer_eof(PeerEofDelivery::ActiveReader);
                    if publish_active_terminal(&inner, &tx) {
                        waker.wake();
                    }

                    // exit_on_close = true (default): also close the write half
                    // so the full socket goes away, matching OTP's
                    // `driver_exit` path (`inet_drv.c:12725`).
                    //
                    // exit_on_close = false: drop only the read half (we break
                    // below and `read_half` drops); the write half stays alive
                    // so the owner can still call gen_tcp:send/2, matching
                    // OTP's `desc_close_read` path (`inet_drv.c:12727`).
                    if inner
                        .exit_on_close
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != 0
                    {
                        // Take and immediately drop the write half to close it.
                        let _ = inner.write_half.lock().await.take();
                    }
                    break;
                }
                Ok(n) => {
                    // Count the wire bytes read for `inet:getstat` (OTP counts
                    // at the driver read level, before framing). One read event
                    // == one `recv_cnt` increment, matching the driver.
                    inner.stats.record_recv(n);
                    // Frame the freshly-read bytes the same way passive `recv`
                    // does, so the active-mode message payload is byte-identical
                    // to the passive result. The current packet mode is read
                    // live (a mid-stream `setopts({packet, _})` takes effect on
                    // the next frame), and framing stops at the active-mode
                    // budget so any remainder is held raw for a later re-frame.
                    let outcome = drain_active_frames_locked(&inner, &buf[..n], &tx).await;
                    if outcome.packet_error {
                        inner.finish_packet_too_large(IoErrorDelivery::ActiveReader);
                        let _ = publish_active_terminal(&inner, &tx);
                        waker.wake();
                        if inner
                            .exit_on_close
                            .load(std::sync::atomic::Ordering::Relaxed)
                            != 0
                        {
                            let _ = inner.write_half.lock().await.take();
                        }
                        break;
                    }
                    if !outcome.alive {
                        break; // receiver dropped: socket deregistered.
                    }
                    // Wake a parked scheduler so it drains the freshly-framed
                    // data promptly. One wake per read event covers the whole
                    // batch of frames pushed above: the scheduler's drain pulls
                    // every buffered message for the socket in a single pass.
                    // This is the active-mode delivery wakeup seam -- without it
                    // a buffered read landing on the reactor thread while the
                    // scheduler is parked idle (`park_for_io`) waits out the
                    // bounded re-poll, stalling timing-sensitive `{active, once}`
                    // protocols (ssh handshakes). Skip the wake when the budget
                    // was exhausted and nothing was delivered (bytes held raw).
                    if outcome.delivered {
                        waker.wake();
                    }
                }
                Err(e) => {
                    let (e, terminal) =
                        inner.finish_io_error(IoDirection::Read, e, IoErrorDelivery::ActiveReader);
                    if terminal {
                        let _ = publish_active_terminal(&inner, &tx);
                    } else {
                        let _ = tx.send(SocketMessage::ErrorThenClosed(crate::classic_error::classic_error_name(&e).to_string()));
                    }
                    waker.wake();
                    if inner
                        .exit_on_close
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != 0
                    {
                        let _ = inner.write_half.lock().await.take();
                    }
                    break;
                }
            }
        }
        // An armed `reader_half` drops here and closes the read side. When the
        // reader is parked passive, the half is back in `inner.read_half` and
        // follows the socket resource lifetime instead.
    })),
    });
}

/// The result of one [`drain_active_frames`] pass.
struct DrainOutcome {
    /// `false` once a `tx.send` failed (the delivery channel was dropped, i.e.
    /// the socket was deregistered): the reader loop must exit.
    alive: bool,
    /// `true` if at least one message was pushed to the channel this pass, so the
    /// reader should wake a parked scheduler. `false` when the pass only buffered
    /// bytes raw (budget exhausted) -- no wake needed.
    delivered: bool,
    /// The current framing header or line exceeded `packet_size`.
    packet_error: bool,
}

#[cfg(test)]
thread_local! {
    static ACTIVE_FRAME_PUBLISHED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn observe_active_frame_publication() {
    let observer = ACTIVE_FRAME_PUBLISHED.with(|slot| slot.borrow_mut().take());
    if let Some(observer) = observer {
        observer();
    }
}

/// Lock the socket's buffer, waiting for any holder, and drain one pass.
async fn drain_active_frames_locked(
    inner: &SocketInner,
    new_bytes: &[u8],
    tx: &std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
) -> DrainOutcome {
    let mut leftover = inner.recv_buf.lock().await;
    drain_active_frames(inner, &mut leftover, new_bytes, tx)
}

/// Frame the socket's buffered stream (any `recv_buf` remainder plus
/// `new_bytes`) under its *current* packet / mode options, pushing one
/// [`SocketMessage`] per complete frame, but only up to the current
/// active-mode framing budgets ([`SocketInner::active_budget`]). Any bytes past
/// the budget stay RAW in `recv_buf` for a later re-frame under whatever options
/// are then current.
///
/// The framing mirrors the passive `recv` path exactly:
///
/// - **raw** (`{packet, 0 | raw}`): the buffered bytes pass through as a single
///   `Data(bytes)`, byte-identical to a raw passive `recv(S, 0)`. Routes
///   through `recv_buf` so a remainder held raw by a *prior* framing mode (e.g.
///   ssh's `{packet, line}` version exchange) is flushed on the switch to raw.
/// - **length / line** (`1`/`2`/`4`/`line`/`sunrm`/`tpkt`/`asn1`/`cdr`/`fcgi`):
///   accumulate into the shared `recv_buf` and emit each complete frame as a
///   binary `Framed { payload: <<bin>> }` (list mode: `FramedList(bytes)`).
///   `message_term` wraps it as `{tcp, S, Frame}`, the same payload a passive
///   `recv` returns.
/// - **http / http_bin**: tokenise lines out of `recv_buf`, parse each against
///   the shared `http_state`, and emit the PARSED structure as
///   `FramedHttp { parsed, binary }`. The `{http_request,...}` tuple is built
///   at delivery in `message_term` (owner `Region` installed) so the `http`-mode
///   charlist string fields do not leak off-slot, and delivered as
///   `{http, S, <tuple>}` (OTP `http_request_inetdrv`).
///
/// # Budget gating (OTP parity)
///
/// OTP's inet driver frames lazily: `{active, once}` delivers exactly one packet
/// then holds the rest RAW; a later `setopts` re-frames the remainder under the
/// then-current options. This reader frames eagerly on read, so it must stop at
/// the budget to avoid pre-framing bytes that a subsequent option change should
/// have re-framed. The ssh handshake depends on it (see
/// [`SocketInner::active_budget`]). A budget of `0` (passive / exhausted)
/// buffers `new_bytes` raw and delivers nothing.
///
/// `leftover` is the socket's locked [`SocketInner::recv_buf`]. The caller
/// awaits that lock, so this pass never loses or misframes bytes to a
/// contended buffer. The wait is bounded because every holder either also
/// holds the read half (which the reader owns here, so it is not running) or
/// keeps the lock for a synchronous span with no `.await` (the buffered-frame
/// fast path and the passive receives' pre-read extraction).
///
/// OTP: `tcp_deliver` frames each complete packet out of the driver's
/// accumulation buffer in active mode exactly as the passive path does.
fn drain_active_frames(
    inner: &SocketInner,
    leftover: &mut Vec<u8>,
    new_bytes: &[u8],
    tx: &std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
) -> DrainOutcome {
    use dreamvm_resources::socket_delivery::SocketMessage;
    use std::sync::atomic::Ordering;

    let _callback = inner
        .option_callback
        .lock()
        .expect("socket option callback mutex poisoned");
    let packet = inner
        .packet_mode
        .lock()
        .expect("packet_mode mutex poisoned")
        .clone();
    let frame_mode = FrameMode::from_packet_mode(&packet);
    // `{mode, list}` delivers the payload as an Erlang string (list of byte
    // integers) instead of a binary, matching a passive `recv` in list mode.
    // OTP `ssh` reads its `{packet, line}` hello banner this way and matches
    // `"SSH-" ++ _` (`ssh_connection_handler.erl:1154`). Read live so a
    // mid-stream `setopts({mode, _})` takes effect on the next frame.
    let binary_mode = inner.binary_mode.load(Ordering::Relaxed) != 0;
    // `{header, N}` splits the leading N bytes of a binary-mode payload into a
    // list prefix (a no-op in list mode and when N == 0). Read live so a
    // mid-stream `setopts({header, _})` takes effect on the next frame.
    let header = inner.header.load(Ordering::Relaxed);
    // `{deliver, port}` is sampled when the reader turns bytes into one active
    // event, matching the inet driver's descriptor lookup at `tcp_reply_data`.
    // A later setopts must not reshape an event already queued for delivery.
    let deliver_term = inner.deliver_term.load(Ordering::Relaxed) != 0;

    // Current active-mode framing budget: -1 unlimited, 0 passive (hold raw),
    // N>0 = N packets left. Read once per pass.
    let budget = inner.active_budget.load(Ordering::SeqCst);
    let unlimited = budget < 0;

    dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Binary, || {
        leftover.extend_from_slice(new_bytes)
    });

    // Passive / exhausted: hold everything raw for a later re-frame (OTP buffers
    // raw in the driver while the socket is passive).
    if budget == 0 {
        return DrainOutcome {
            alive: true,
            delivered: false,
            packet_error: false,
        };
    }

    // Frames left to deliver this pass; `i64::MAX` stands in for unlimited.
    let mut remaining: i64 = if unlimited { i64::MAX } else { budget };
    let mut delivered = false;
    let mut alive = true;

    // Raw / unframed: deliver the whole buffered remainder as one message and
    // spend one credit. `recv_buf` is normally empty for a raw socket, so this
    // is byte-identical to the historical `Data(new_bytes)` shape; when a prior
    // framing mode left a raw remainder, this flushes it under the new options.
    let Some(mode) = frame_mode else {
        let data: Vec<u8> = std::mem::take(leftover);
        if data.is_empty() {
            // A re-arm with nothing buffered: nothing to deliver.
            return DrainOutcome {
                alive: true,
                delivered: false,
                packet_error: false,
            };
        }
        let msg = if !deliver_term {
            port_data_message(data, binary_mode, header)
        } else if binary_mode {
            if header == 0 {
                SocketMessage::Data(data)
            } else {
                SocketMessage::Framed { data, header }
            }
        } else {
            // List mode: carry raw bytes so the charlist is consed in-slot at
            // delivery (GC-reclaimable), not off-slot here on the reader task
            // `message_term` renders it as `{tcp, S, Charlist}`.
            SocketMessage::FramedList(data)
        };
        consume_active_frame_credit(inner);
        alive = send_active_message(inner, tx, msg).is_ok();
        return DrainOutcome {
            alive,
            delivered: true,
            packet_error: false,
        };
    };

    // Read the current line delimiter live (a mid-stream setopts may have
    // changed it). HTTP always uses '\n'; line-mode uses the socket's delimiter.
    let line_delim = inner.line_delimiter.load(Ordering::Relaxed);
    let packet_size = inner.packet_size.load(Ordering::Relaxed);

    match mode {
        FrameMode::Http { binary } => {
            use crate::http_parser::{HttpState, parse_line};
            while remaining > 0 {
                if inner.active_budget.load(Ordering::SeqCst)
                    != if unlimited { -1 } else { remaining }
                {
                    break;
                }
                let line = match dreamvm_alloc::with_current_category(
                    dreamvm_alloc::AllocationCategory::Binary,
                    || {
                        try_extract_frame_limited(
                            leftover,
                            &FrameMode::Http { binary },
                            b'\n',
                            packet_size,
                        )
                    },
                ) {
                    Ok(Some(line)) => line,
                    Ok(None) => break,
                    Err(FrameError::PacketTooLarge) => {
                        leftover.clear();
                        return DrainOutcome {
                            alive: true,
                            delivered,
                            packet_error: true,
                        };
                    }
                };
                if !deliver_term {
                    consume_active_frame_credit(inner);
                    if send_active_message(inner, tx, port_data_message(line, binary_mode, header))
                        .is_err()
                    {
                        alive = false;
                        break;
                    }
                    delivered = true;
                    remaining -= 1;
                    continue;
                }
                let state = match inner.http_state.load(Ordering::Relaxed) {
                    0 => HttpState::StartLine,
                    _ => HttpState::Header,
                };
                let (parsed, next) = parse_line(&line, state);
                inner.http_state.store(
                    match next {
                        HttpState::StartLine => 0,
                        HttpState::Header => 1,
                    },
                    Ordering::Relaxed,
                );
                // Ship the PARSED structure, not a built term: the
                // `{http_request,...}` tuple -- and, in `http` (charlist) mode,
                // its string fields' cons spines -- are built at delivery in
                // `message_term` with the owner's `Region` installed. Building
                // the charlist here on the reader task (no process arena) would
                // strand it in the immortal `Box`-RAII form the Cheney GC never
                // reclaims (the HTTP analogue of the `FramedList`
                // list-mode leak). The parse must stay here -- it advances the
                // shared `http_state` for the next line -- but the term build
                // defers.
                consume_active_frame_credit(inner);
                if tx
                    .send(SocketMessage::FramedHttp { parsed, binary })
                    .is_err()
                {
                    alive = false;
                    break;
                }
                #[cfg(test)]
                observe_active_frame_publication();
                delivered = true;
                remaining -= 1;
            }
        }
        other => {
            while remaining > 0 {
                if inner.active_budget.load(Ordering::SeqCst)
                    != if unlimited { -1 } else { remaining }
                {
                    break;
                }
                let frame = match dreamvm_alloc::with_current_category(
                    dreamvm_alloc::AllocationCategory::Binary,
                    || try_extract_frame_limited(leftover, &other, line_delim, packet_size),
                ) {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break,
                    Err(FrameError::PacketTooLarge) => {
                        leftover.clear();
                        return DrainOutcome {
                            alive: true,
                            delivered,
                            packet_error: true,
                        };
                    }
                };
                // Binary mode: pre-build the (Arc-backed) binary payload. List
                // mode: carry raw bytes so the charlist is consed in-slot at
                // delivery, not off-slot here.
                let msg = if !deliver_term {
                    port_data_message(frame, binary_mode, header)
                } else if binary_mode {
                    SocketMessage::Framed {
                        data: frame,
                        header,
                    }
                } else {
                    SocketMessage::FramedList(frame)
                };
                consume_active_frame_credit(inner);
                if send_active_message(inner, tx, msg).is_err() {
                    alive = false;
                    break;
                }
                delivered = true;
                remaining -= 1;
            }
        }
    }

    // Un-extracted bytes remain raw for the next pass's current options.
    // Every credit is already committed before its frame becomes visible.

    DrainOutcome {
        alive,
        delivered,
        packet_error: false,
    }
}

// Commit the frame's credit before the channel makes it visible. A consumer
// may immediately rearm or make the socket passive after receiving it; there
// must be no later stale write from this framing pass. Update the current
// finite credit rather than overwriting a concurrent arm with a sampled count.
fn consume_active_frame_credit(inner: &SocketInner) {
    use std::sync::atomic::Ordering;
    let _ = inner
        .active_budget
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |budget| {
            (budget > 0).then_some(budget.saturating_sub(1))
        });
}

// OTP io.c counts driver_output{,2,_binary} bytes before mailbox enqueue.
// erl_drv_output_term does not contribute. The admitted reader retains the
// original port source; explicit close suppresses a closing driver's callback.
#[allow(
    clippy::result_large_err,
    reason = "refusal returns the original admitted socket message without allocating"
)]
fn send_active_message(
    inner: &SocketInner,
    tx: &std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
    message: dreamvm_resources::socket_delivery::SocketMessage,
) -> Result<(), std::sync::mpsc::SendError<dreamvm_resources::socket_delivery::SocketMessage>> {
    if let dreamvm_resources::socket_delivery::SocketMessage::PortData { data, .. } = &message
        && !inner.closed.load(std::sync::atomic::Ordering::Acquire)
        && let Some(source) = inner.port_activity.as_ref()
    {
        source.record_driver_input(data.len());
    }
    let result = tx.send(message);
    #[cfg(test)]
    if result.is_ok() {
        observe_active_frame_publication();
    }
    result
}

/// Build one classic inet port-protocol data event without allocating BEAM
/// list cells off-slot. The scheduler applies `mode` / `header` while building
/// the owner-local mailbox term.
fn port_data_message(
    data: Vec<u8>,
    binary_mode: bool,
    header: u32,
) -> dreamvm_resources::socket_delivery::SocketMessage {
    dreamvm_resources::socket_delivery::SocketMessage::PortData {
        data,
        list: !binary_mode,
        header,
    }
}

/// Return the cached remote peer address for a socket.
///
/// Connected-socket addresses are immutable; the value is cached at
/// `SocketState::new` from a synchronous `getpeername` call, matching the
/// result OTP's `prim_inet:peername` would return from a live `getpeername`
/// syscall (`lib/kernel/src/inet.erl` `peername/1`). Returns `None` if the
/// address was not available at construction (socket already closed, or OS
/// error -- rare).
pub fn socket_peer_addr(inner: &SocketInner) -> Option<Endpoint> {
    inner.peer_addr.clone()
}

/// Return the cached local address for a socket.
///
/// Cached at `SocketState::new` from a synchronous `getsockname` call.
/// OTP's `prim_inet:sockname` calls `getsockname` per-call; the result is
/// identical for a connected socket (`lib/kernel/src/inet.erl` `sockname/1`).
/// Returns `None` if the address was not available at construction.
pub fn socket_local_addr(inner: &SocketInner) -> Option<Endpoint> {
    inner.local_addr.clone()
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

/// How `socket_recv_framed` resolves one frame from the leftover buffer.
///
/// Mirrors the inet driver's `tcp_remain` packet split for the framed
/// `{packet, _}` modes DREAM honours on the passive `recv` path.
#[derive(Debug)]
pub(crate) enum FrameMode {
    /// `{packet, line}` -- one line per frame, delimiter (`\n`) included, just
    /// like OTP's `TCP_PB_LINE`. `recv` returns each line up to and including
    /// the first `\n`.
    Line,
    /// `{packet, 1 | 2 | 4}` -- an N-byte big-endian length prefix; the prefix
    /// is stripped and the payload returned. `TCP_PB_1`/`TCP_PB_2`/`TCP_PB_4`.
    LenPrefix(u8),
    /// `{packet, http | http_bin}` -- one HTTP line per recv, parsed into a
    /// `{http_request | http_response | http_header | http_eoh | http_error}`
    /// structure via [`crate::http_parser`]. `binary` is `true` for `http_bin`
    /// (strings rendered as binaries) and `false` for `http` (charlists).
    /// `TCP_PB_HTTP` / `TCP_PB_HTTP_BIN`.
    Http { binary: bool },
    /// `{packet, sunrm}` -- Sun RPC record marking (`TCP_PB_RM`). A 4-byte
    /// big-endian header whose top bit is a last-fragment marker and whose low
    /// 31 bits are the record length: `plen = get_int32 & 0x7fffffff`. The frame
    /// returned is the **whole record including the 4-byte header** -- OTP's
    /// `packet_get_body` leaves `TCP_PB_RM` "as is" (`packet_parser.h:152`), and
    /// the fragment marker bit is never coalesced (each record is one frame).
    /// `packet_parser.c:286`.
    Sunrm,
    /// `{packet, tpkt}` -- ISO 8073 / RFC 1006 (`TCP_PB_TPKT`). A 4-byte header
    /// `03 00 LenHi LenLo` where `Len` (big-endian, bytes 2..4) is the total
    /// packet length **including** the 4-byte header. The whole packet (header +
    /// body) is returned. `packet_parser.c:451`.
    Tpkt,
    /// `{packet, asn1}` -- BER/DER TLV (`TCP_PB_ASN1`). Reads the tag (short or
    /// long `0x1f` form) and the definite-length encoding (short or long form)
    /// to find the total TLV length; the whole TLV (tag + length + content) is
    /// returned. `packet_parser.c:324`.
    Asn1,
    /// `{packet, cdr}` -- CORBA GIOP (`TCP_PB_CDR`). A 12-byte GIOP header
    /// (`GIOP` magic + major + minor + flags + message_type + 4-byte
    /// message_size) where flags bit 0 selects the byte order of `message_size`.
    /// The whole message (12-byte header + body) is returned. `packet_parser.c:365`.
    Cdr,
    /// `{packet, fcgi}` -- FastCGI record (`TCP_PB_FCGI`). An 8-byte header
    /// (version, type, requestId(2), contentLength(2), paddingLength, reserved).
    /// The frame returned is the 8-byte header + `contentLength` bytes; the
    /// trailing `paddingLength` bytes are stripped (OTP's `packet_get_body`
    /// subtracts `paddingLength`, `packet_parser.h:158`). `packet_parser.c:379`.
    Fcgi,
    /// The pinned packet decoder rejects an unrecognized enum after input arrives.
    Invalid,
}

impl FrameMode {
    /// Map a stored [`PacketMode`] to a framed-recv mode, or `None` for raw
    /// (`{packet, 0 | raw}`), which uses the plain [`socket_recv`] path.
    ///
    /// Unknown named modes return `None` and use raw passthrough.
    ///
    /// `http`/`httph` map to `Http { binary: false }` and `http_bin`/`httph_bin`
    /// to `Http { binary: true }`. OTP exposes only `http` and `http_bin` as the
    /// user-set option (the `httph*` variants are internal driver states), but
    /// `prim_inet` accepts them as aliases, so we map them too.
    pub(crate) fn from_packet_mode(mode: &PacketMode) -> Option<FrameMode> {
        match mode {
            PacketMode::DriverWord(_) => Some(FrameMode::Invalid),
            PacketMode::Size(0) => None,
            PacketMode::Size(n @ (1 | 2 | 4)) => Some(FrameMode::LenPrefix(*n)),
            PacketMode::Size(_) => None,
            PacketMode::Named(s) if s == "line" => Some(FrameMode::Line),
            PacketMode::Named(s) if s == "http" || s == "httph" => {
                Some(FrameMode::Http { binary: false })
            }
            PacketMode::Named(s) if s == "http_bin" || s == "httph_bin" => {
                Some(FrameMode::Http { binary: true })
            }
            PacketMode::Named(s) if s == "sunrm" => Some(FrameMode::Sunrm),
            PacketMode::Named(s) if s == "tpkt" => Some(FrameMode::Tpkt),
            PacketMode::Named(s) if s == "asn1" => Some(FrameMode::Asn1),
            PacketMode::Named(s) if s == "cdr" => Some(FrameMode::Cdr),
            PacketMode::Named(s) if s == "fcgi" => Some(FrameMode::Fcgi),
            PacketMode::Named(s) if s == "raw" => None,
            PacketMode::Named(_) => None,
        }
    }
}

/// Split one line (up to and including the first occurrence of `delim`) out of
/// `buf`, leaving the remainder in place. `None` if `delim` is not present
/// yet.
///
/// Shared by `{packet, line}` (where `delim` is the socket's current
/// `line_delimiter`, defaulting to `\n`) and the `{packet, http*}` line
/// tokeniser (which always uses `\n`). The HTTP parser strips the trailing
/// CRLF itself.
///
/// OTP: the `TCP_PB_LINE_LF` framing mode includes the delimiter in the
/// returned frame. `INET_LOPT_LINE_DELIM` controls the delimiter byte.
fn try_extract_line(buf: &mut Vec<u8>, delim: u8) -> Option<Vec<u8>> {
    let pos = buf.iter().position(|&b| b == delim)?;
    // Include the delimiter, matching OTP's TCP_PB_LINE.
    Some(buf.drain(..=pos).collect())
}

/// Try to split one complete frame out of `buf`, returning it and leaving the
/// remainder in place. `None` means the buffer does not yet hold a full frame
/// and more bytes must be read from the socket.
///
/// `delim` is the line-split byte used by `FrameMode::Line` (from
/// `SoftOpts::line_delimiter`). `FrameMode::Http` always uses `\n`: the
/// HTTP parser expects LF-terminated lines regardless of any `{line_delimiter,
/// C}` setopts.
/// Passive-recv fast path: if a complete frame is already buffered in
/// `recv_buf` from a prior read, extract and return its bytes synchronously,
/// with no socket read, no `NativeOutcome::Trap`, no tokio task spawn (the
/// per-op trap/scheduler round-trip). `None` means "trap as usual" (the buffer
/// has no complete frame yet, or the fast path must not run).
///
/// Fires only when BOTH guards hold:
/// - **Passive** (`active_budget == 0`): an active socket's reader task owns the
///   read half and `recv_buf` and delivers frames itself, so a synchronous
///   passive extract here would race it / double-deliver. Passive recv is the
///   only `recv_buf` user when the budget is 0.
/// - **`recv_buf.try_lock()` succeeds**: we run on the scheduler slot and must
///   never `.await`; `try_lock` is non-blocking. A held lock (a concurrent
///   framed recv, or an active reader mid-drain) falls back to the trap.
///
/// `Http` is excluded: its payload is a parsed `{http_request,...}` tuple built
/// on the trap's http path from a parsed line, not raw frame bytes. Raw
/// (`{packet, 0}`, `mode == None`) is not a caller here; it has no frame
/// boundary to pre-extract; the caller only consults this for a framed mode.
///
/// Because the caller builds the payload term from these bytes IN the BIF body
/// (on-slot, arena installed), the resulting cons cells (list mode) land in the
/// process young region and are GC-reclaimable, unlike the trap path, whose
/// off-slot build + `copy_into(off_heap)` leaks. So the fast path is also
/// leak-free for buffered frames.
pub(crate) fn try_buffered_frame(inner: &SocketInner, mode: &FrameMode) -> Option<Vec<u8>> {
    use std::sync::atomic::Ordering;
    if matches!(mode, FrameMode::Http { .. }) {
        return None;
    }
    if inner.active_budget.load(Ordering::SeqCst) != 0 {
        return None; // active socket: the reader delivers; do not race it.
    }
    let mut leftover = inner.recv_buf.try_lock().ok()?;
    let delim = inner.line_delimiter.load(Ordering::Relaxed);
    let packet_size = inner.packet_size.load(Ordering::Relaxed);
    let frame = try_extract_frame_limited(&mut leftover, mode, delim, packet_size)
        .ok()
        .flatten()?;
    record_passive_port_body(inner, frame.len());
    Some(frame)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameError {
    PacketTooLarge,
}

/// Extract one frame after applying OTP's `packet_size` rule.
///
/// The limit is checked from the framing header before the body is buffered.
/// That is both the inet-driver behavior and an important allocation bound:
/// a peer cannot make DREAM retain gigabytes merely by declaring a huge frame.
fn try_extract_frame_limited(
    buf: &mut Vec<u8>,
    mode: &FrameMode,
    delim: u8,
    packet_size: u32,
) -> Result<Option<Vec<u8>>, FrameError> {
    if !buf.is_empty() && matches!(mode, FrameMode::Invalid) {
        return Err(FrameError::PacketTooLarge);
    }
    if header_is_malformed(buf, mode) {
        return Err(FrameError::PacketTooLarge);
    }
    if packet_size != 0 && packet_size_exceeded(buf, mode, delim, packet_size as usize) {
        return Err(FrameError::PacketTooLarge);
    }
    Ok(try_extract_frame(buf, mode, delim))
}

/// A complete header that can never become valid. OTP's `packet_parser`
/// takes its `error` branch for these and `tcp_remain` fails the receive with
/// `emsgsize`; a truncated header is still "more".
fn header_is_malformed(buf: &[u8], mode: &FrameMode) -> bool {
    match mode {
        FrameMode::Tpkt => {
            buf.len() >= 4
                && (buf[0] != 3 || {
                    let total = u32::from(u16::from_be_bytes([buf[2], buf[3]]));
                    length_wraps(4, total.wrapping_sub(4))
                })
        }
        FrameMode::Cdr => {
            buf.len() >= 12
                && (&buf[..4] != b"GIOP" || {
                    let bytes = [buf[8], buf[9], buf[10], buf[11]];
                    let plen = if buf[6] & 1 == 1 {
                        u32::from_le_bytes(bytes)
                    } else {
                        u32::from_be_bytes(bytes)
                    };
                    length_wraps(12, plen)
                })
        }
        FrameMode::Fcgi => buf.len() >= 8 && buf[0] != 1,
        FrameMode::LenPrefix(width) => declared_be_len(buf, *width as usize)
            .is_some_and(|plen| length_wraps(*width as usize, plen as u32)),
        FrameMode::Sunrm => buf.len() >= 4 && length_wraps(4, be32(buf, 0) & 0x7fff_ffff),
        FrameMode::Asn1 => asn1_length_index(buf).is_some_and(|idx| {
            buf.get(idx).is_some_and(|first| {
                let width = (first & 0x7f) as usize;
                if first & 0x80 == 0 {
                    return false;
                }
                if width > 4 {
                    return buf.len() > idx + width;
                }
                declared_be_len(&buf[idx + 1..], width)
                    .is_some_and(|plen| length_wraps(idx + 1 + width, plen as u32))
            })
        }),
        _ => false,
    }
}

/// OTP's wrap-around protection in `packet_parser`'s `remain`: the signed
/// `hlen + plen` total must not fall below the header length.
fn length_wraps(header_len: usize, plen: u32) -> bool {
    ((header_len as u32).wrapping_add(plen) as i32) < header_len as i32
}

fn packet_size_exceeded(buf: &[u8], mode: &FrameMode, delim: u8, max: usize) -> bool {
    match mode {
        FrameMode::Invalid => false,
        FrameMode::Line => line_size_exceeded(buf, delim, max, false),
        FrameMode::Http { .. } => line_size_exceeded(buf, b'\n', max, true),
        FrameMode::LenPrefix(width) => {
            declared_be_len(buf, *width as usize).is_some_and(|n| n > max)
        }
        FrameMode::Sunrm => (buf.len() >= 4)
            .then(|| (be32(buf, 0) & 0x7fff_ffff) as usize)
            .is_some_and(|n| n > max),
        FrameMode::Tpkt => {
            if buf.len() < 4 || buf[0] != 3 {
                false
            } else {
                let total = u16::from_be_bytes([buf[2], buf[3]]) as usize;
                total >= 4 && total - 4 > max
            }
        }
        FrameMode::Asn1 => asn1_body_len(buf).is_some_and(|n| n > max),
        FrameMode::Cdr => {
            if buf.len() < 12 || &buf[..4] != b"GIOP" {
                false
            } else {
                let bytes = [buf[8], buf[9], buf[10], buf[11]];
                let n = if buf[6] & 1 == 1 {
                    u32::from_le_bytes(bytes)
                } else {
                    u32::from_be_bytes(bytes)
                };
                n as usize > max
            }
        }
        FrameMode::Fcgi => {
            if buf.len() < 8 || buf[0] != 1 {
                false
            } else {
                let content = u16::from_be_bytes([buf[4], buf[5]]) as usize;
                content + buf[6] as usize > max
            }
        }
    }
}

fn line_size_exceeded(buf: &[u8], delim: u8, max: usize, http: bool) -> bool {
    match buf.iter().position(|&b| b == delim) {
        Some(pos) => pos + 1 > max,
        // `packet_parser.c` uses `n > max_plen` for line mode, but `n >=
        // max_plen` for HTTP while it waits for a newline.
        None => {
            if http {
                buf.len() >= max
            } else {
                buf.len() > max
            }
        }
    }
}

fn declared_be_len(buf: &[u8], width: usize) -> Option<usize> {
    if buf.len() < width {
        return None;
    }
    Some(
        buf[..width]
            .iter()
            .fold(0usize, |length, &byte| (length << 8) | byte as usize),
    )
}

/// Index of the ASN.1 length field once the whole tag has arrived.
fn asn1_length_index(buf: &[u8]) -> Option<usize> {
    if buf.len() < 2 {
        return None;
    }
    let mut idx = 0;
    if buf[idx] & 0x1f == 0x1f {
        idx += 1;
        while idx < buf.len() && buf[idx] & 0x80 != 0 {
            idx += 1;
        }
        if idx + 1 >= buf.len() {
            return None;
        }
        idx += 1;
    } else {
        idx += 1;
    }
    Some(idx)
}

fn asn1_body_len(buf: &[u8]) -> Option<usize> {
    let idx = asn1_length_index(buf)?;
    let first = *buf.get(idx)?;
    if first & 0x80 == 0 {
        return Some(first as usize);
    }
    let width = (first & 0x7f) as usize;
    if width > 4 || idx + 1 + width > buf.len() {
        return None;
    }
    declared_be_len(&buf[idx + 1..], width)
}

fn try_extract_frame(buf: &mut Vec<u8>, mode: &FrameMode, delim: u8) -> Option<Vec<u8>> {
    match mode {
        FrameMode::Invalid => None,
        FrameMode::Line => try_extract_line(buf, delim),
        FrameMode::Http { .. } => try_extract_line(buf, b'\n'),
        FrameMode::LenPrefix(n) => {
            let n = *n as usize;
            if buf.len() < n {
                return None;
            }
            let mut len: usize = 0;
            for &b in &buf[..n] {
                len = (len << 8) | b as usize;
            }
            if buf.len() < n + len {
                return None;
            }
            // Return exactly `len` payload bytes, then remove the whole frame.
            let frame = buf[n..n + len].to_vec();
            buf.drain(..n + len);
            Some(frame)
        }
        FrameMode::Sunrm => try_extract_sunrm(buf),
        FrameMode::Tpkt => try_extract_tpkt(buf),
        FrameMode::Asn1 => try_extract_asn1(buf),
        FrameMode::Cdr => try_extract_cdr(buf),
        FrameMode::Fcgi => try_extract_fcgi(buf),
    }
}

/// Read a 4-byte big-endian integer from `buf[off..off+4]`.
fn be32(buf: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// Split off a complete frame of `total` bytes from the front of `buf`, or
/// `None` if fewer than `total` bytes are buffered. The whole frame (header
/// included) is returned, matching OTP's `packet_get_body` "return as is"
/// default.
fn take_total(buf: &mut Vec<u8>, total: usize) -> Option<Vec<u8>> {
    if buf.len() < total {
        return None;
    }
    Some(buf.drain(..total).collect())
}

/// `{packet, sunrm}` (`TCP_PB_RM`): 4-byte big-endian header, top bit a
/// last-fragment marker, low 31 bits the record length. Frame = 4-byte header +
/// `plen` payload bytes, returned whole.
fn try_extract_sunrm(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    const HLEN: usize = 4;
    if buf.len() < HLEN {
        return None;
    }
    let plen = (be32(buf, 0) & 0x7fff_ffff) as usize;
    take_total(buf, HLEN + plen)
}

/// `{packet, tpkt}` (`TCP_PB_TPKT`): header `03 00 LenHi LenLo`; `Len` (bytes
/// 2..4, big-endian) is the total length *including* the 4-byte header. A
/// header whose version byte is not `3` never frames; `header_is_malformed`
/// turns it into `emsgsize` before this runs.
fn try_extract_tpkt(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    const HLEN: usize = 4;
    if buf.len() < HLEN {
        return None;
    }
    if buf[0] != 3 {
        // Bad TPKT version: OTP errors. Refuse to frame (no progress).
        return None;
    }
    let total = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if total < HLEN {
        return None;
    }
    take_total(buf, total)
}

/// `{packet, asn1}` (`TCP_PB_ASN1`): BER/DER TLV. Decode the tag (short, or long
/// `0x1f` form with continuation bytes) and the definite-length encoding (short
/// form `0x00..0x7f`, or long form `0x8N` with N length bytes). Returns the
/// whole TLV (tag + length + content).
fn try_extract_asn1(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    // Need at least a tag byte and a length byte.
    if buf.len() < 2 {
        return None;
    }
    let mut idx = 0usize; // cursor over the header (tag + length bytes)
    // Tag: long form if the low 5 bits are all set (0x1f).
    if buf[idx] & 0x1f == 0x1f {
        idx += 1;
        // Skip continuation bytes (high bit set).
        while idx < buf.len() && buf[idx] & 0x80 == 0x80 {
            idx += 1;
        }
        // One more tag byte (the final low-bit-clear octet) must be present,
        // plus a following length byte.
        if idx + 1 >= buf.len() {
            return None;
        }
        idx += 1; // consume the final tag octet
    } else {
        idx += 1; // single-byte tag
    }
    // `idx` now points at the length field; one length byte must be present.
    if idx >= buf.len() {
        return None;
    }
    let len_byte = buf[idx];
    let plen: usize;
    if len_byte & 0x80 == 0x80 {
        // Long length form: low 7 bits = number of subsequent length bytes.
        let num = (len_byte & 0x7f) as usize;
        idx += 1;
        if num > 4 {
            // OTP errors on >4 length bytes; refuse to frame.
            return None;
        }
        if idx + num > buf.len() {
            return None;
        }
        let mut v: usize = 0;
        for &b in &buf[idx..idx + num] {
            v = (v << 8) | b as usize;
        }
        plen = v;
        idx += num;
    } else {
        // Short length form: the byte IS the length.
        plen = len_byte as usize;
        idx += 1;
    }
    take_total(buf, idx + plen)
}

/// `{packet, cdr}` (`TCP_PB_CDR`): 12-byte GIOP header. `message_size` (bytes
/// 8..12) is read in big- or little-endian per flags bit 0 (byte 6). The whole
/// message (12-byte header + `message_size` body) is returned.
fn try_extract_cdr(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    const HLEN: usize = 12;
    if buf.len() < HLEN {
        return None;
    }
    if &buf[0..4] != b"GIOP" {
        // Bad magic: OTP errors. Refuse to frame.
        return None;
    }
    let flags = buf[6];
    let size_bytes = [buf[8], buf[9], buf[10], buf[11]];
    let plen = if flags & 0x01 == 0x01 {
        u32::from_le_bytes(size_bytes)
    } else {
        u32::from_be_bytes(size_bytes)
    } as usize;
    take_total(buf, HLEN + plen)
}

/// `{packet, fcgi}` (`TCP_PB_FCGI`): 8-byte record header. The total record is
/// header + `contentLength` (bytes 4..6, big-endian) + `paddingLength` (byte 6),
/// but the delivered frame STRIPS the trailing padding (OTP's `packet_get_body`
/// subtracts `paddingLength`): the frame returned is the
/// 8-byte header + `contentLength` content bytes.
fn try_extract_fcgi(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    const HLEN: usize = 8;
    if buf.len() < HLEN {
        return None;
    }
    if buf[0] != 1 {
        // Bad FastCGI version (must be FCGI_VERSION_1). OTP errors; refuse.
        return None;
    }
    let content_len = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let padding_len = buf[6] as usize;
    let total = HLEN + content_len + padding_len;
    if buf.len() < total {
        return None;
    }
    // Drain the whole record off the buffer (header + content + padding), but
    // return only header + content (padding stripped from the payload).
    let mut frame: Vec<u8> = buf.drain(..total).collect();
    frame.truncate(HLEN + content_len);
    Some(frame)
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
fn write_int_opt(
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

#[derive(Debug)]
pub(crate) struct ClassicSendfileWorkerUnavailable;
impl std::fmt::Display for ClassicSendfileWorkerUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("sendfile worker unavailable")
    }
}
impl std::error::Error for ClassicSendfileWorkerUnavailable {}

// The classic sendfile operation owns this socket's existing write-half lock
// for the entire transfer. Reads run on the existing admitted blocking worker;
// writes use the half's ordinary Tokio readiness and terminal state machine.
//
// # Errors
// Returns the exact positioned-read or write error, closure or cancellation.
// Worker refusal occurs without invoking the refused closure.
pub(crate) async fn socket_sendfile_selected<F>(
    inner: SocketInner,
    offset: u64,
    count: u64,
    duplicate: F,
    workers: (
        Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting>,
        dreamvm_resources::blocking_pool::BlockingAdmission,
    ),
    mut bytes: Vec<u8>,
    cancellation: (
        dreamvm_resources::CancelToken,
        dreamvm_resources::CancelOnDrop,
    ),
) -> Result<u64, std::io::Error>
where
    F: FnOnce() -> Result<std::os::fd::OwnedFd, std::io::Error> + Send + 'static,
{
    use dreamvm_resources::native_trap::submit_pre_admitted_blocking_with;
    use std::os::unix::fs::FileExt;
    use tokio::io::AsyncWriteExt;
    let (accounting, mut admission) = workers;
    let (cancel, guard) = cancellation;
    let mut guard = Some(guard);
    let failure = socket_closed_error;
    // Register before checking closure: notify_waiters stores no permit.
    let shutdown = inner.shutdown.notified();
    tokio::pin!(shutdown);
    shutdown.as_mut().enable();
    if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
        drop(guard.take());
        return Err(failure());
    }
    let mut writer = tokio::select! {
        biased;
        _ = &mut shutdown => { drop(guard.take()); return Err(failure()); }
        writer = inner.write_half.lock() => writer,
    };
    inner.preflight_io(IoDirection::Write)?;
    if writer.is_none() || cancel.is_cancelled() {
        return Err(failure());
    }
    // The worker owns its duplicated input until publication or cancellation.
    let job = submit_pre_admitted_blocking_with(
        Arc::clone(&accounting),
        admission,
        cancel.clone(),
        move |cancel, admission| {
            let result = if cancel.is_cancelled() {
                Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
            } else {
                duplicate().map(std::fs::File::from)
            };
            (result, admission)
        },
    )
    .map_err(|_| std::io::Error::other(ClassicSendfileWorkerUnavailable))?;
    let Some((file, credit)) = (tokio::select! {
        biased;
        _ = &mut shutdown => { drop(guard.take()); return Err(failure()); }
        result = job => result,
    }) else {
        return Err(failure());
    };
    admission = credit;
    let mut file = file?;
    let limit = if count == 0 { i64::MAX as u64 } else { count };
    let mut sent = 0_u64;
    let result = 'transfer: loop {
        if cancel.is_cancelled() {
            break Err(failure());
        }
        if let Err(error) = inner.preflight_io(IoDirection::Write) {
            break Err(error);
        }
        if sent == limit {
            break Ok(sent);
        }
        let take = (limit - sent).min(bytes.len() as u64) as usize;
        let position = match offset.checked_add(sent) {
            Some(value) => value,
            None => break Err(std::io::Error::from(rustix::io::Errno::INVAL)),
        };
        let source = file;
        let job = match submit_pre_admitted_blocking_with(
            Arc::clone(&accounting),
            admission,
            cancel.clone(),
            move |cancel, admission| {
                let result = if cancel.is_cancelled() {
                    Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
                } else {
                    loop {
                        match source.read_at(&mut bytes[..take], position) {
                            Err(error)
                                if error.kind() == std::io::ErrorKind::Interrupted
                                    && !cancel.is_cancelled() =>
                            {
                                continue;
                            }
                            result => break result,
                        }
                    }
                };
                (result, source, bytes, admission)
            },
        ) {
            Ok(job) => job,
            Err(_) => break Err(std::io::Error::other(ClassicSendfileWorkerUnavailable)),
        };
        let Some((read, source, buffer, credit)) = (tokio::select! {
            biased;
            _ = &mut shutdown => { drop(guard.take()); break Err(failure()); }
            result = job => result,
        }) else {
            break Err(failure());
        };
        file = source;
        bytes = buffer;
        admission = credit;
        let read = match read {
            Ok(read) => read,
            Err(error) => break Err(error),
        };
        if read == 0 {
            break Ok(sent);
        }
        let mut consumed = 0;
        while consumed < read {
            if cancel.is_cancelled() {
                break 'transfer Err(failure());
            }
            if let Err(error) = inner.preflight_io(IoDirection::Write) {
                break 'transfer Err(error);
            }
            let Some(half) = writer.as_mut() else {
                break 'transfer Err(failure());
            };
            let written = tokio::select! {
                biased;
                _ = &mut shutdown => { drop(guard.take()); break 'transfer Err(failure()); }
                result = half.write(&bytes[consumed..read]) => result,
            };
            match written {
                Ok(0) => break 'transfer Err(std::io::Error::from(std::io::ErrorKind::WriteZero)),
                Ok(written) => {
                    consumed += written;
                    sent += written as u64;
                }
                Err(error) => break 'transfer Err(error),
            }
        }
    };
    // inet_drv tcp_inet_sendfile tracks its reply prefix but does not invoke
    // inet_output_count. Classic sendfile does not count as ordinary sends.
    result.map_err(|error| {
        inner
            .finish_io_error(IoDirection::Write, error, IoErrorDelivery::PassiveCurrent)
            .0
    })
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
mod tests {
    use super::*;

    #[cfg(feature = "getopts-requested-kernel")]
    #[test]
    fn requested_option_snapshot_matches_full_reader_on_real_socket_families() {
        let mut all = KernelOptMask::default();
        for name in [
            "recbuf",
            "sndbuf",
            "nodelay",
            "keepalive",
            "reuseaddr",
            "linger",
            "tos",
            "priority",
            "reuseport",
            "broadcast",
            "dontroute",
            "ttl",
            "recvtos",
            "recvttl",
            "keepidle",
            "keepintvl",
            "keepcnt",
            "ipv6_v6only",
            "recvtclass",
            "tclass",
            "multicast_if",
            "multicast_ttl",
            "multicast_loop",
        ] {
            all.include_name(name);
        }
        for (domain, kind) in [
            (socket2::Domain::IPV4, socket2::Type::STREAM),
            (socket2::Domain::IPV4, socket2::Type::DGRAM),
            (socket2::Domain::IPV6, socket2::Type::DGRAM),
            (socket2::Domain::UNIX, socket2::Type::DGRAM),
        ] {
            let socket = socket2::Socket::new(domain, kind, None).unwrap();
            let full = read_kernel_opts(&socket);
            assert_eq!(read_requested_kernel_opts(&socket, all), full);
            let mut recbuf = KernelOptMask::default();
            recbuf.include_name("recbuf");
            let single = read_requested_kernel_opts(&socket, recbuf);
            assert_eq!(single.recbuf, full.recbuf);
            assert!(single.sndbuf.is_none());
            assert!(single.reuseaddr.is_none());
            assert_eq!(single.multicast_if, MulticastInterface::Unavailable);
        }
    }

    #[cfg(feature = "getopts-requested-kernel")]
    #[test]
    fn retained_requested_snapshot_does_not_resample_after_descriptor_changes() {
        let socket =
            socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        socket.set_reuse_address(false).unwrap();
        let mut mask = KernelOptMask::default();
        mask.include_name("reuseaddr");
        let saved = read_requested_kernel_opts(&socket, mask);
        socket.set_reuse_address(true).unwrap();
        assert_eq!(saved.reuseaddr, Some(false));
        assert_eq!(
            read_requested_kernel_opts(&socket, mask).reuseaddr,
            Some(true)
        );
        drop(socket);
        assert_eq!(saved.reuseaddr, Some(false));
    }

    #[test]
    fn tcp_terminal_errno_normalization_matches_operation_and_shutdown_state() {
        use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};

        assert_eq!(
            normalized_terminal(IoDirection::Read, ConnectionReset, false, false),
            Some(NormalizedTerminal::Reset)
        );
        assert_eq!(
            normalized_terminal(IoDirection::Write, ConnectionReset, false, false),
            Some(NormalizedTerminal::Reset)
        );
        assert_eq!(
            normalized_terminal(IoDirection::Write, BrokenPipe, false, false),
            Some(NormalizedTerminal::Reset)
        );
        assert_eq!(
            normalized_terminal(IoDirection::Write, BrokenPipe, true, false),
            Some(NormalizedTerminal::ExplicitWriteShutdown)
        );
        assert_eq!(
            normalized_terminal(IoDirection::Read, BrokenPipe, false, false),
            None
        );
        assert_eq!(
            normalized_terminal(IoDirection::Read, ConnectionAborted, false, true),
            Some(NormalizedTerminal::Reset)
        );
        assert_eq!(
            normalized_terminal(IoDirection::Write, ConnectionAborted, false, true),
            Some(NormalizedTerminal::Reset)
        );
        assert_eq!(
            normalized_terminal(IoDirection::Read, ConnectionAborted, false, false),
            None
        );
    }

    /// Build a send future the way a trap admits it: attributed to a process.
    fn attributed_send(
        inner: &SocketInner,
        data: Vec<u8>,
    ) -> impl Future<Output = std::io::Result<()>> + Send + 'static + use<> {
        let pid = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(1, 0)
            .expect("pid");
        dreamvm_resources::async_bif::set_current_pid(pid);
        let sending = socket_send(inner, data);
        dreamvm_resources::async_bif::clear_current_pid();
        sending
    }

    #[tokio::test]
    async fn a_send_that_fits_the_kernel_buffer_finishes_on_its_first_poll() {
        let (inner, _peer) = loopback_pair_inner().await;
        let mut sending = Box::pin(attributed_send(&inner, vec![1; 1024]));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(
            matches!(sending.as_mut().poll(&mut context), Poll::Ready(Ok(()))),
            "an immediate send needs no spawned task"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn send_timeout_close_ends_a_write_blocked_on_a_silent_peer() {
        use tokio::io::AsyncReadExt;
        let (inner, mut peer) = loopback_pair_inner().await;
        let total = 256 * 1024 * 1024;
        let sending = attributed_send(&inner, vec![0xAA; total]);
        let timed_out = tokio::time::timeout(std::time::Duration::from_millis(200), sending).await;
        assert!(timed_out.is_err(), "the peer is not reading");
        socket_close_discarding(&inner);

        // `inner` stays alive, as a registry entry would: only the abort can
        // hand the peer its EOF, and it must do so without the whole payload.
        let mut received = 0usize;
        let mut chunk = vec![0u8; 1 << 20];
        let eof = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match peer.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => received += n,
                }
            }
        })
        .await;
        assert!(eof.is_ok(), "the peer never saw the close");
        assert!(received < total, "the discarded output was still delivered");
        drop(inner);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_sender_that_dies_waiting_for_the_writer_lock_sends_nothing() {
        use tokio::io::AsyncReadExt;
        let (inner, mut peer) = loopback_pair_inner().await;
        let first = tokio::spawn(attributed_send(&inner, vec![0xAA; 16 * 1024 * 1024]));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let second = tokio::spawn(attributed_send(&inner, vec![0xBB; 16]));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        // The second sender's process dies while queued behind the first.
        second.abort();
        let _ = second.await;

        let mut seen = Vec::new();
        let mut chunk = vec![0u8; 1 << 20];
        while let Ok(Ok(n)) =
            tokio::time::timeout(std::time::Duration::from_millis(500), peer.read(&mut chunk)).await
        {
            if n == 0 {
                break;
            }
            seen.extend_from_slice(&chunk[..n]);
        }
        first.await.expect("first sender").expect("first send");
        assert_eq!(seen.len(), 16 * 1024 * 1024, "only the first write is sent");
        assert!(!seen.contains(&0xBB));
    }

    async fn loopback_pair_inner() -> (SocketInner, tokio::net::TcpStream) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind terminal-state loopback");
        let address = listener.local_addr().expect("loopback address");
        let connect = tokio::spawn(async move { tokio::net::TcpStream::connect(address).await });
        let (server, _) = listener.accept().await.expect("accept terminal-state peer");
        let client = connect
            .await
            .expect("join connector")
            .expect("connect peer");
        (
            SocketState::new(
                AcceptedStream::Tcp(server),
                None,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            )
            .expect("socket state")
            .clone_inner(),
            client,
        )
    }

    async fn loopback_inner() -> SocketInner {
        loopback_pair_inner().await.0
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn active_reader_frames_after_complete_option_callback() {
        use dreamvm_resources::socket_delivery::{ActiveMode, SocketMessage};
        use std::sync::atomic::Ordering;
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;

        for already_armed in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind option callback peer");
            let address = listener.local_addr().expect("peer address");
            let connect =
                tokio::spawn(async move { tokio::net::TcpStream::connect(address).await });
            let (server, _) = listener
                .accept()
                .await
                .expect("accept option callback peer");
            let mut peer = connect
                .await
                .expect("join connector")
                .expect("connect peer");
            let state = SocketState::new(
                AcceptedStream::Tcp(server),
                None,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            )
            .expect("socket state");
            let inner = state.clone_inner();
            let (tx, rx) = std::sync::mpsc::channel();
            let registry = dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            );
            let mut sender = Some(tx);
            if already_armed {
                inner.arm_budget(ActiveMode::Once);
                spawn_socket_reader(
                    inner.clone(),
                    sender.take().expect("one reader"),
                    registry.waker(),
                    &tokio::runtime::Handle::current(),
                );
                peer.write_all(b"before")
                    .await
                    .expect("initial ready bytes");
                assert!(matches!(
                    rx.recv_timeout(Duration::from_secs(5)).expect("initial list frame"),
                    SocketMessage::FramedList(bytes) if bytes == b"before"
                ));
            }
            let initial_reads = inner.stats.snapshot()[1];
            peer.write_all(b"ready")
                .await
                .expect("ready callback bytes");
            let (armed_tx, armed_rx) = std::sync::mpsc::channel();
            let (finish_tx, finish_rx) = std::sync::mpsc::channel();
            let callback = std::thread::spawn(move || {
                let _callback = state.inner().option_callback.lock().expect("callback gate");
                // The encoded callback can arm before applying its later mode.
                state.inner().arm_budget(ActiveMode::Once);
                armed_tx.send(()).expect("publish active prefix");
                let _ = finish_rx.recv();
                state.update_soft_opts(|options| options.binary_mode = 1);
            });
            armed_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("callback active prefix");
            if let Some(sender) = sender.take() {
                spawn_socket_reader(
                    inner.clone(),
                    sender,
                    registry.waker(),
                    &tokio::runtime::Handle::current(),
                );
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                while inner.read_half.lock().await.is_some() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("original reader owns the ready socket before callback completion");
            assert!(
                matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
                "framing cannot publish through an unfinished option callback"
            );
            finish_tx
                .send(())
                .expect("complete original option callback");
            callback.join().expect("join option callback");
            assert!(matches!(
                rx.recv_timeout(Duration::from_secs(5)).expect("binary frame after callback"),
                SocketMessage::Data(bytes) if bytes == b"ready"
            ));
            assert_eq!(inner.stats.snapshot()[1], initial_reads + 1);
            assert_eq!(inner.active_budget.load(Ordering::SeqCst), 0);
            inner.closed.store(true, Ordering::Release);
            inner.shutdown.notify_waiters();
        }
    }

    #[tokio::test]
    async fn passive_send_reset_installs_one_delayed_recv_result() {
        for (show, expected) in [
            (false, std::io::ErrorKind::UnexpectedEof),
            (true, std::io::ErrorKind::ConnectionReset),
        ] {
            let inner = loopback_inner().await;
            inner
                .show_econnreset
                .store(show, std::sync::atomic::Ordering::Relaxed);
            let (current, terminal) = inner.finish_io_error(
                IoDirection::Write,
                std::io::Error::new(std::io::ErrorKind::ConnectionReset, "synthetic reset"),
                IoErrorDelivery::PassiveCurrent,
            );
            assert!(terminal);
            assert_eq!(current.kind(), expected);
            assert_eq!(
                inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                expected
            );
            assert_eq!(
                inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                std::io::ErrorKind::NotConnected
            );
            assert_eq!(
                inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
                std::io::ErrorKind::NotConnected
            );
        }
    }

    #[tokio::test]
    async fn peer_eof_exit_on_close_true_is_closed_once_then_enotconn() {
        let inner = loopback_inner().await;

        assert_eq!(
            inner
                .finish_peer_eof(PeerEofDelivery::PassiveCurrent)
                .kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );
        assert_eq!(
            inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );
    }

    #[tokio::test]
    async fn peer_eof_exit_on_close_false_keeps_closed_reads_and_open_writes() {
        let inner = loopback_inner().await;
        inner
            .exit_on_close
            .store(0, std::sync::atomic::Ordering::Relaxed);

        assert_eq!(
            inner
                .finish_peer_eof(PeerEofDelivery::PassiveCurrent)
                .kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        for _ in 0..2 {
            assert_eq!(
                inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
            assert!(inner.preflight_io(IoDirection::Write).is_ok());
        }
        assert_eq!(
            inner
                .io_terminal
                .lock()
                .expect("terminal state")
                .delayed_write,
            Some(TerminalReason::Closed),
            "open graceful writes must not consume the dormant close"
        );
    }

    #[tokio::test]
    async fn packet_too_large_exit_on_close_true_is_emsgsize_then_enotconn() {
        let inner = loopback_inner().await;

        let current = inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
        #[cfg(unix)]
        assert_eq!(current.raw_os_error(), Some(libc::EMSGSIZE));
        #[cfg(not(unix))]
        assert_eq!(current.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(
            inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );
        assert_eq!(
            inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );
    }

    #[tokio::test]
    async fn packet_too_large_exit_on_close_false_parks_reads_and_keeps_writes_live() {
        use tokio::io::AsyncReadExt as _;

        let (inner, mut peer) = loopback_pair_inner().await;
        inner
            .exit_on_close
            .store(0, std::sync::atomic::Ordering::Relaxed);

        let current = inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
        #[cfg(unix)]
        assert_eq!(current.raw_os_error(), Some(libc::EMSGSIZE));
        #[cfg(not(unix))]
        assert_eq!(current.kind(), std::io::ErrorKind::InvalidData);
        let _ = inner.read_half.lock().await.take();
        assert!(inner.preflight_io(IoDirection::Read).is_ok());
        assert!(inner.preflight_io(IoDirection::Write).is_ok());
        let mut later_read = Box::pin(passive_read_half(&inner));
        tokio::select! {
            biased;
            _ = &mut later_read => panic!("disabled packet read completed instead of awaiting its timeout"),
            () = tokio::task::yield_now() => {}
        }

        socket_send(&inner, b"x".to_vec())
            .await
            .expect("packet failure must leave the write direction live");
        let mut byte = [0_u8; 1];
        peer.read_exact(&mut byte)
            .await
            .expect("peer receives data after a read-only packet failure");
        assert_eq!(&byte, b"x");

        socket_close(&inner);
        let error = match later_read.await {
            Ok(_) => panic!("explicit close returned read ownership"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn active_packet_too_large_retains_one_error_then_closed_notice() {
        use dreamvm_resources::socket_delivery::{ActiveMode, SocketMessage};

        let inner = loopback_inner().await;
        inner.arm_budget(ActiveMode::True);
        let (tx, rx) = std::sync::mpsc::channel();

        let current = inner.finish_packet_too_large(IoErrorDelivery::ActiveReader);
        #[cfg(unix)]
        assert_eq!(current.raw_os_error(), Some(libc::EMSGSIZE));
        #[cfg(not(unix))]
        assert_eq!(current.kind(), std::io::ErrorKind::InvalidData);
        assert!(publish_active_terminal(&inner, &tx));
        assert!(matches!(
            rx.try_recv().expect("active packet terminal"),
            SocketMessage::ErrorThenClosed(reason) if reason == "emsgsize"
        ));
        assert!(!publish_active_terminal(&inner, &tx));
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn explicit_close_signal_ignores_packet_terminal_wakeups() {
        let inner = loopback_inner().await;
        let mut signal = Box::pin(socket_closed_signal(&inner));
        tokio::select! {
            biased;
            () = &mut signal => panic!("an open socket completed its close signal"),
            () = tokio::task::yield_now() => {}
        }

        inner.finish_packet_too_large(IoErrorDelivery::PassiveCurrent);
        tokio::select! {
            biased;
            () = &mut signal => panic!("a terminal-only wake completed the close signal"),
            () = tokio::task::yield_now() => {}
        }

        socket_close(&inner);
        tokio::time::timeout(std::time::Duration::from_millis(500), signal)
            .await
            .expect("explicit close completes the close signal");
    }

    #[tokio::test]
    async fn exhausted_active_once_and_multi_delay_peer_eof_for_passive_recv() {
        use dreamvm_resources::socket_delivery::ActiveMode;

        for mode in [ActiveMode::Once, ActiveMode::Multi(2)] {
            let inner = loopback_inner().await;
            inner.arm_budget(mode);
            inner
                .active_budget
                .store(0, std::sync::atomic::Ordering::SeqCst);

            inner.finish_peer_eof(PeerEofDelivery::ActiveReader);
            assert_eq!(inner.claim_active_terminal_notice(), None);
            assert_eq!(
                inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
            assert_eq!(
                inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                std::io::ErrorKind::NotConnected
            );
        }
    }

    #[tokio::test]
    async fn passive_recv_waits_for_exhausted_reader_handoff_or_terminal() {
        use tokio::io::AsyncWriteExt;

        let (inner, mut peer) = loopback_pair_inner().await;
        let owned = inner
            .read_half
            .lock()
            .await
            .take()
            .expect("simulate active reader ownership");
        let mut recv = Box::pin(socket_recv(&inner, 0));
        tokio::select! {
            biased;
            result = &mut recv => panic!("passive recv returned before handoff: {result:?}"),
            () = tokio::task::yield_now() => {}
        }

        *inner.read_half.lock().await = Some(owned);
        inner.read_handoff.notify_waiters();
        peer.write_all(b"after-handoff")
            .await
            .expect("write after reader handoff");
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_millis(500), recv)
                .await
                .expect("passive recv resumes after handoff")
                .expect("handoff must not become enotconn"),
            b"after-handoff"
        );

        let (terminal_inner, _terminal_peer) = loopback_pair_inner().await;
        terminal_inner
            .show_econnreset
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let _owned = terminal_inner
            .read_half
            .lock()
            .await
            .take()
            .expect("simulate terminal reader ownership");
        let mut terminal_recv = Box::pin(socket_recv(&terminal_inner, 0));
        tokio::select! {
            biased;
            result = &mut terminal_recv => {
                panic!("passive recv returned before reader terminal: {result:?}")
            }
            () = tokio::task::yield_now() => {}
        }

        let (_, transitioned) = terminal_inner.finish_io_error(
            IoDirection::Read,
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reader reset"),
            IoErrorDelivery::ActiveReader,
        );
        assert!(transitioned);
        assert_eq!(
            terminal_recv.await.unwrap_err().kind(),
            std::io::ErrorKind::ConnectionReset,
            "the waiting recv must consume the durable terminal, not enotconn"
        );
    }

    #[tokio::test]
    async fn framed_recv_waits_for_exhausted_reader_handoff_or_terminal() {
        use tokio::io::AsyncWriteExt;

        let (inner, mut peer) = loopback_pair_inner().await;
        let owned = inner
            .read_half
            .lock()
            .await
            .take()
            .expect("simulate framed active-reader ownership");
        let mut recv = Box::pin(socket_recv_framed(&inner, FrameMode::Line));
        tokio::select! {
            biased;
            result = &mut recv => panic!("framed recv returned before handoff: {result:?}"),
            () = tokio::task::yield_now() => {}
        }

        *inner.read_half.lock().await = Some(owned);
        inner.read_handoff.notify_waiters();
        peer.write_all(b"line-after-handoff\n")
            .await
            .expect("write line after reader handoff");
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_millis(500), recv)
                .await
                .expect("framed recv resumes after handoff")
                .expect("framed handoff must not become enotconn"),
            b"line-after-handoff\n"
        );

        let (terminal_inner, _terminal_peer) = loopback_pair_inner().await;
        terminal_inner
            .show_econnreset
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let _owned = terminal_inner
            .read_half
            .lock()
            .await
            .take()
            .expect("simulate framed terminal reader ownership");
        let mut terminal_recv = Box::pin(socket_recv_framed(&terminal_inner, FrameMode::Line));
        tokio::select! {
            biased;
            result = &mut terminal_recv => {
                panic!("framed recv returned before reader terminal: {result:?}")
            }
            () = tokio::task::yield_now() => {}
        }

        let (_, transitioned) = terminal_inner.finish_io_error(
            IoDirection::Read,
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "framed reader reset"),
            IoErrorDelivery::ActiveReader,
        );
        assert!(transitioned);
        assert_eq!(
            terminal_recv.await.unwrap_err().kind(),
            std::io::ErrorKind::ConnectionReset,
            "framed recv must consume the durable terminal, not enotconn"
        );
    }

    #[tokio::test]
    async fn http_recv_waits_for_exhausted_reader_handoff_or_terminal() {
        use crate::http_parser::{HttpParsed, HttpUri};
        use tokio::io::AsyncWriteExt;

        let (inner, mut peer) = loopback_pair_inner().await;
        let owned = inner
            .read_half
            .lock()
            .await
            .take()
            .expect("simulate HTTP active-reader ownership");
        let mut recv = Box::pin(socket_recv_http(&inner));
        tokio::select! {
            biased;
            result = &mut recv => panic!("HTTP recv returned before handoff: {result:?}"),
            () = tokio::task::yield_now() => {}
        }

        *inner.read_half.lock().await = Some(owned);
        inner.read_handoff.notify_waiters();
        peer.write_all(b"GET / HTTP/1.1\r\n")
            .await
            .expect("write HTTP line after reader handoff");
        let parsed = tokio::time::timeout(std::time::Duration::from_millis(500), recv)
            .await
            .expect("HTTP recv resumes after handoff")
            .expect("HTTP handoff must not become enotconn");
        assert!(matches!(
            parsed,
            HttpParsed::Request {
                method: Ok("GET"),
                uri: HttpUri::AbsPath(path),
                version,
            } if path == b"/" && version.major == 1 && version.minor == 1
        ));

        let (terminal_inner, _terminal_peer) = loopback_pair_inner().await;
        terminal_inner
            .show_econnreset
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let _owned = terminal_inner
            .read_half
            .lock()
            .await
            .take()
            .expect("simulate HTTP terminal reader ownership");
        let mut terminal_recv = Box::pin(socket_recv_http(&terminal_inner));
        tokio::select! {
            biased;
            result = &mut terminal_recv => {
                panic!("HTTP recv returned before reader terminal: {result:?}")
            }
            () = tokio::task::yield_now() => {}
        }

        let (_, transitioned) = terminal_inner.finish_io_error(
            IoDirection::Read,
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "HTTP reader reset"),
            IoErrorDelivery::ActiveReader,
        );
        assert!(transitioned);
        assert_eq!(
            terminal_recv.await.unwrap_err().kind(),
            std::io::ErrorKind::ConnectionReset,
            "HTTP recv must consume the durable terminal, not enotconn"
        );
    }

    #[tokio::test]
    async fn exhausted_reader_reactivation_drains_buffer_without_new_network_data() {
        use dreamvm_resources::socket_delivery::{
            ActiveMode, SocketDeliveryRegistry, SocketMessage,
        };

        let (inner, _peer) = loopback_pair_inner().await;
        *inner.packet_mode.lock().expect("packet mode") = PacketMode::Named("line".to_string());
        inner.recv_buf.lock().await.extend_from_slice(b"one\ntwo\n");

        let registry = SocketDeliveryRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let (tx, rx) = std::sync::mpsc::channel();
        inner.arm_budget(ActiveMode::Once);
        spawn_socket_reader(
            inner.clone(),
            tx,
            registry.waker(),
            &tokio::runtime::Handle::current(),
        );

        let next_message = || async {
            loop {
                match rx.try_recv() {
                    Ok(message) => break message,
                    Err(std::sync::mpsc::TryRecvError::Empty) => tokio::task::yield_now().await,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        panic!("active reader delivery disconnected")
                    }
                }
            }
        };
        let first = tokio::time::timeout(std::time::Duration::from_millis(500), next_message())
            .await
            .expect("first active-once delivery");
        assert!(matches!(first, SocketMessage::FramedList(bytes) if bytes == b"one\n"));

        tokio::time::timeout(std::time::Duration::from_millis(500), async {
            loop {
                if inner.read_half.lock().await.is_some() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("exhausted reader returns the read half");

        inner.arm_budget(ActiveMode::Once);
        let second = tokio::time::timeout(std::time::Duration::from_millis(500), next_message())
            .await
            .expect("reactivation drains buffered remainder");
        assert!(matches!(second, SocketMessage::FramedList(bytes) if bytes == b"two\n"));

        socket_close(&inner);
    }

    #[tokio::test]
    async fn exact_recv_keeps_partial_bytes_when_its_timeout_fires() {
        use tokio::io::AsyncWriteExt;

        let (inner, mut peer) = loopback_pair_inner().await;
        peer.write_all(&[1, 2, 3]).await.unwrap();
        let timed_out = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            socket_recv(&inner, 5),
        )
        .await;
        assert!(timed_out.is_err(), "only three of five bytes have arrived");

        peer.write_all(&[4, 5]).await.unwrap();
        let resumed =
            tokio::time::timeout(std::time::Duration::from_secs(5), socket_recv(&inner, 5))
                .await
                .expect("the first three bytes are still buffered");
        assert_eq!(resumed.unwrap(), [1, 2, 3, 4, 5]);
    }

    #[tokio::test]
    async fn any_length_recv_returns_bytes_an_exact_recv_left_buffered_first() {
        use tokio::io::AsyncWriteExt;

        let (inner, mut peer) = loopback_pair_inner().await;
        peer.write_all(&[1, 2, 3]).await.unwrap();
        let timed_out = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            socket_recv(&inner, 5),
        )
        .await;
        assert!(timed_out.is_err());

        peer.write_all(&[4, 5]).await.unwrap();
        let first = socket_recv(&inner, 0).await.unwrap();
        assert_eq!(first, [1, 2, 3], "buffered bytes precede newer kernel data");
        assert_eq!(socket_recv(&inner, 0).await.unwrap(), [4, 5]);
    }

    #[tokio::test]
    async fn bytes_read_by_a_reader_are_kept_while_a_passive_recv_waits_for_the_half() {
        // An active reader owns the read half (taken out of its slot) when a
        // passive framed receive starts waiting for the handoff.
        let (inner, _peer) = loopback_pair_inner().await;
        let half = inner.read_half.lock().await.take();
        let waiting = {
            let inner = inner.clone();
            tokio::spawn(async move { socket_recv_framed(&inner, FrameMode::Line).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let (tx, _rx) = std::sync::mpsc::channel();
        drain_active_frames_locked(&inner, b"ab", &tx).await;
        assert_eq!(
            &*inner
                .recv_buf
                .try_lock()
                .expect("buffer is free for the reader"),
            b"ab",
            "bytes the reader already took from the kernel must not be dropped"
        );

        waiting.abort();
        drop(half);
    }

    #[tokio::test]
    async fn drain_waits_for_a_contended_buffer_and_keeps_the_framing() {
        use dreamvm_resources::socket_delivery::ActiveMode;

        let inner = loopback_inner().await;
        *inner.packet_mode.lock().expect("packet mode") = PacketMode::Named("line".to_string());
        inner.arm_budget(ActiveMode::True);
        let (tx, rx) = std::sync::mpsc::channel();

        // The buffered-frame fast path holds the lock for a synchronous span.
        let held = inner.recv_buf.lock().await;
        let mut drain = Box::pin(drain_active_frames_locked(&inner, b"one\ntwo\n", &tx));
        let pending = tokio::time::timeout(std::time::Duration::from_millis(50), &mut drain).await;
        assert!(pending.is_err(), "the drain waits instead of giving up");
        assert!(
            rx.try_recv().is_err(),
            "nothing is shipped unframed meanwhile"
        );

        drop(held);
        let outcome = drain.await;
        assert!(outcome.alive && outcome.delivered);
        assert_eq!(rx.try_iter().count(), 2, "both lines arrive as two frames");
    }

    #[tokio::test]
    async fn close_ends_a_send_parked_on_a_full_buffer() {
        let (inner, _peer_that_never_reads) = loopback_pair_inner().await;
        let send = tokio::spawn(socket_send(&inner, vec![0u8; 256 << 20]));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!send.is_finished(), "the peer is not reading");

        socket_close(&inner);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), send)
            .await
            .expect("close wakes the parked send")
            .unwrap();
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
    }

    // Linux reports a full AF_UNIX datagram queue as EAGAIN; macOS says ENOBUFS.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[tokio::test]
    async fn datagram_send_to_a_full_receiver_answers_eagain_instead_of_parking() {
        let dir = std::env::temp_dir().join(format!("dream-udp-eagain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("receiver.sock");
        let _stalled_receiver = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
        let sender = DatagramSocket::Unix(tokio::net::UnixDatagram::unbound().unwrap());
        let destination = Endpoint::Unix(path.as_os_str().as_encoded_bytes().to_vec());

        let datagram = [0u8; 1000];
        let outcome = (0..100_000).find_map(|_| sender.send_to(&datagram, &destination).err());
        std::fs::remove_dir_all(&dir).unwrap();

        let error = outcome.expect("the receiver queue fills long before 100000 datagrams");
        assert_eq!(error.raw_os_error(), Some(libc::EAGAIN));
    }

    #[tokio::test]
    async fn passive_read_shapes_share_the_peer_eof_transition() {
        let raw = loopback_inner().await;
        assert_eq!(
            socket_recv(&raw, 0).await.unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            socket_recv(&raw, 0).await.unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );

        let exact = loopback_inner().await;
        assert_eq!(
            socket_recv(&exact, 1).await.unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            socket_recv(&exact, 1).await.unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );

        let framed = loopback_inner().await;
        assert_eq!(
            socket_recv_framed(&framed, FrameMode::Line)
                .await
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            socket_recv_framed(&framed, FrameMode::Line)
                .await
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotConnected
        );

        let http = loopback_inner().await;
        assert_eq!(
            socket_recv_http(&http).await.unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            socket_recv_http(&http).await.unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notice_stored_before_reader_arms_is_delivered_once() {
        use dreamvm_resources::socket_delivery::{
            ActiveMode, SocketDeliveryRegistry, SocketMessage,
        };
        use std::time::Duration;

        let inner = loopback_inner().await;
        inner
            .show_econnreset
            .store(true, std::sync::atomic::Ordering::Relaxed);
        inner.arm_budget(ActiveMode::True);
        let (_, terminal) = inner.finish_io_error(
            IoDirection::Write,
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset before reader"),
            IoErrorDelivery::PassiveCurrent,
        );
        assert!(terminal);

        let registry = SocketDeliveryRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_socket_reader(
            inner,
            tx,
            registry.waker(),
            &tokio::runtime::Handle::current(),
        );

        let (first, duplicate) = tokio::task::spawn_blocking(move || {
            (
                rx.recv_timeout(Duration::from_millis(500)),
                rx.recv_timeout(Duration::from_millis(50)),
            )
        })
        .await
        .expect("join active notice receiver");
        assert!(matches!(
            first.expect("durable terminal notice"),
            SocketMessage::ErrorThenClosed(reason) if reason == "econnreset"
        ));
        assert!(duplicate.is_err(), "terminal notice must be published once");
    }

    #[tokio::test]
    async fn hidden_and_shown_read_resets_preserve_opposite_write_law() {
        for (show, first_write) in [
            (false, std::io::ErrorKind::UnexpectedEof),
            (true, std::io::ErrorKind::NotConnected),
        ] {
            let inner = loopback_inner().await;
            inner
                .show_econnreset
                .store(show, std::sync::atomic::Ordering::Relaxed);
            let (_, terminal) = inner.finish_io_error(
                IoDirection::Read,
                std::io::Error::new(std::io::ErrorKind::ConnectionReset, "read reset"),
                IoErrorDelivery::PassiveCurrent,
            );
            assert!(terminal);
            assert_eq!(
                inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
                first_write
            );
            assert_eq!(
                inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
                std::io::ErrorKind::NotConnected
            );
        }
    }

    #[tokio::test]
    async fn exhausted_active_once_and_multi_delay_one_reset_then_closed() {
        use dreamvm_resources::socket_delivery::ActiveMode;

        for mode in [ActiveMode::Once, ActiveMode::Multi(2)] {
            for (show, first_read) in [
                (false, std::io::ErrorKind::UnexpectedEof),
                (true, std::io::ErrorKind::ConnectionReset),
            ] {
                let inner = loopback_inner().await;
                inner
                    .exit_on_close
                    .store(0, std::sync::atomic::Ordering::Relaxed);
                inner
                    .show_econnreset
                    .store(show, std::sync::atomic::Ordering::Relaxed);
                inner.arm_budget(mode);
                inner
                    .active_budget
                    .store(0, std::sync::atomic::Ordering::SeqCst);

                let (_, terminal) = inner.finish_io_error(
                    IoDirection::Read,
                    std::io::Error::new(std::io::ErrorKind::ConnectionReset, "exhausted reset"),
                    IoErrorDelivery::ActiveReader,
                );
                assert!(terminal);
                assert_eq!(inner.claim_active_terminal_notice(), None);
                assert_eq!(
                    inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                    first_read
                );
                assert_eq!(
                    inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                    std::io::ErrorKind::UnexpectedEof
                );
                assert!(inner.preflight_io(IoDirection::Write).is_ok());
            }
        }
    }

    #[tokio::test]
    async fn active_reset_notice_is_claimed_exactly_once() {
        let inner = loopback_inner().await;
        inner
            .show_econnreset
            .store(true, std::sync::atomic::Ordering::Relaxed);
        inner.arm_budget(dreamvm_resources::socket_delivery::ActiveMode::True);

        let left = inner.clone();
        let right = inner.clone();
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let left_barrier = Arc::clone(&barrier);
        let left_task = tokio::spawn(async move {
            left_barrier.wait().await;
            left.finish_io_error(
                IoDirection::Read,
                std::io::Error::new(std::io::ErrorKind::ConnectionReset, "read reset"),
                IoErrorDelivery::ActiveReader,
            )
        });
        let right_barrier = Arc::clone(&barrier);
        let right_task = tokio::spawn(async move {
            right_barrier.wait().await;
            right.finish_io_error(
                IoDirection::Write,
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "write pipe"),
                IoErrorDelivery::PassiveCurrent,
            )
        });
        barrier.wait().await;
        let _ = left_task.await.expect("join read terminal transition");
        let _ = right_task.await.expect("join write terminal transition");

        assert_eq!(
            inner.claim_active_terminal_notice(),
            Some(TerminalReason::ConnectionReset)
        );
        assert_eq!(inner.claim_active_terminal_notice(), None);
    }

    #[tokio::test]
    async fn exit_on_close_false_read_reset_is_delivered_once_then_closed() {
        for (show, current_kind) in [
            (false, std::io::ErrorKind::UnexpectedEof),
            (true, std::io::ErrorKind::ConnectionReset),
        ] {
            let inner = loopback_inner().await;
            inner
                .exit_on_close
                .store(0, std::sync::atomic::Ordering::Relaxed);
            inner
                .show_econnreset
                .store(show, std::sync::atomic::Ordering::Relaxed);
            let (current, terminal) = inner.finish_io_error(
                IoDirection::Read,
                std::io::Error::new(std::io::ErrorKind::ConnectionReset, "read reset"),
                IoErrorDelivery::PassiveCurrent,
            );
            assert!(terminal);
            assert_eq!(current.kind(), current_kind);
            for _ in 0..2 {
                assert_eq!(
                    inner.preflight_io(IoDirection::Read).unwrap_err().kind(),
                    std::io::ErrorKind::UnexpectedEof
                );
                assert!(inner.preflight_io(IoDirection::Write).is_ok());
            }
        }
    }

    #[tokio::test]
    async fn hidden_exit_on_close_false_reset_defers_opposite_close_until_write_fails() {
        let inner = loopback_inner().await;
        inner
            .exit_on_close
            .store(0, std::sync::atomic::Ordering::Relaxed);

        let (read, terminal) = inner.finish_io_error(
            IoDirection::Read,
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "hidden read reset"),
            IoErrorDelivery::PassiveCurrent,
        );
        assert!(terminal);
        assert_eq!(read.kind(), std::io::ErrorKind::UnexpectedEof);
        assert!(
            inner.preflight_io(IoDirection::Write).is_ok(),
            "the open write half must reach its syscall"
        );

        let (first_send, terminal) = inner.finish_io_error(
            IoDirection::Write,
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "peer no longer reads"),
            IoErrorDelivery::PassiveCurrent,
        );
        assert!(terminal);
        assert_eq!(first_send.kind(), std::io::ErrorKind::UnexpectedEof);
        assert_eq!(
            inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            inner.preflight_io(IoDirection::Write).unwrap_err().kind(),
            std::io::ErrorKind::NotConnected
        );
    }

    #[tokio::test]
    async fn immediate_successful_write_shutdown_keeps_epipe_reset_gated() {
        let inner = loopback_inner().await;
        inner
            .show_econnreset
            .store(true, std::sync::atomic::Ordering::Relaxed);
        socket_shutdown(&inner, std::net::Shutdown::Write).expect("shutdown write");
        assert!(
            !inner
                .io_terminal
                .lock()
                .expect("terminal state")
                .shutdown_wr_done,
            "an immediate successful shutdown is not OTP's queued async completion"
        );

        let (current, terminal) = inner.finish_io_error(
            IoDirection::Write,
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "local write shutdown"),
            IoErrorDelivery::PassiveCurrent,
        );
        assert!(terminal);
        assert_eq!(current.kind(), std::io::ErrorKind::ConnectionReset);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn named_priority_reaches_the_host_and_survives_tos_changes() {
        let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("bind UDP priority probe");

        socket_set_priority(&socket, 3).expect("set unprivileged SO_PRIORITY");
        assert_eq!(read_priority_opt(&socket), Some(3));

        socket_set_tos(&socket, 8);
        assert_eq!(read_priority_opt(&socket), Some(3));

        assert!(socket_set_priority(&socket, -1).is_err());
        assert_eq!(read_priority_opt(&socket), Some(3));
    }

    /// End-to-end active-mode delivery wakeup seam: a real loopback `{active,
    /// once}` reader task fires the registry waker after a buffered read, so a
    /// parked scheduler is woken deterministically rather than waiting out its
    /// idle re-poll.
    ///
    /// This is the integration half of the ssh-kex lane fix (the socket-free seam
    /// proof lives in `dreamvm-sched`): it drives `spawn_socket_reader` over a
    /// real loopback socket, hands it a `SocketDeliveryWaker` whose registered
    /// callback pokes a local `Notify`, writes the "peer" bytes, and asserts the
    /// `Notify` fires promptly. Before the fix the reader fired no waker, so this
    /// `notified()` future never resolved within the window.
    ///
    /// Failing-first contract: the await is bounded at 500 ms (generous vs the
    /// few-ms loopback round-trip); a missing reader-side wake leaves it
    /// unresolved and the `timeout` errors. Not wall-clock-exact: any prompt wake
    /// passes; only the absence of a wake (the bug) fails.
    #[tokio::test]
    async fn active_once_reader_fires_delivery_waker_on_buffered_read() {
        use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;
        use std::sync::Arc;
        use std::time::Duration;
        use tokio::io::AsyncWriteExt;
        use tokio::net::{TcpListener, TcpStream};

        // Real loopback TCP pair.
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let connect = tokio::spawn(async move { TcpStream::connect(addr).await });
        let (server, _) = listener.accept().await.expect("accept loopback");
        let mut client = connect.await.expect("join connect").expect("connect");

        // A registry with a scheduler-style waker callback that pokes a Notify --
        // the same shape `Scheduler::register_socket_delivery_waker` installs.
        let registry = SocketDeliveryRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let notify = Arc::new(tokio::sync::Notify::new());
        let notify_for_waker = Arc::clone(&notify);
        registry.register_waker(Arc::new(move || notify_for_waker.notify_one()));

        // Arm the reader over the server side, {active, once}, with the registry's
        // fan-out waker -- exactly the `inet:setopts({active, once})` wiring.
        let state = SocketState::new(
            AcceptedStream::Tcp(server),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .expect("socket state");
        let inner = state.clone_inner();
        // Seed the {active, once} framing budget the real arm path sets, so the
        // reader delivers (rather than holding raw) the first packet.
        inner.arm_budget(dreamvm_resources::socket_delivery::ActiveMode::Once);
        let (tx, _rx) = std::sync::mpsc::channel();
        let handle = tokio::runtime::Handle::current();
        spawn_socket_reader(inner, tx, registry.waker(), &handle);

        // Arm the notified() future, then let the peer send. The reader's
        // buffered read must fire the waker -> notify resolves.
        let notify_clone = Arc::clone(&notify);
        let waiter = tokio::spawn(async move { notify_clone.notified().await });
        tokio::task::yield_now().await;
        client
            .write_all(b"hello-ssh-kex")
            .await
            .expect("peer write");

        tokio::time::timeout(Duration::from_millis(500), waiter)
            .await
            .expect("reader must fire the delivery waker within 500 ms of a buffered read")
            .expect("waiter task must not panic");
    }

    #[tokio::test]
    async fn socket_statistics_history_and_pending_guard_preserve_driver_quantities() {
        let stats = Arc::new(SocketStats::new(Arc::new(
            dreamvm_resources::io_accounting::IoAccounting::new(),
        )));
        stats.record_recv(10);
        stats.record_recv(30);
        stats.record_recv(20);
        stats.record_send(10);
        stats.record_send(30);
        assert_eq!(stats.snapshot(), [60, 3, 30, 20, 3, 40, 2, 30, 20, 0]);
        stats.record_recv(0);
        stats.record_send(0);
        assert_eq!(stats.snapshot()[1], 4);
        assert_eq!(stats.snapshot()[6], 3);
        let mut first = PendingSocketSend::admit(Arc::clone(&stats), 100).expect("first buffer");
        let second = PendingSocketSend::admit(Arc::clone(&stats), 200).expect("queued buffer");
        assert_eq!(stats.snapshot()[9], 300);
        first.written(40);
        drop(first);
        assert_eq!(
            stats.pending_send.load(std::sync::atomic::Ordering::SeqCst),
            200
        );
        drop(second);
        assert_eq!(
            stats.pending_send.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        let registry = Arc::new(
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            ),
        );
        let owner = registry.identity_domain().mint_pid(1, 0).expect("owner");
        let port = registry.identity_domain().mint_port(1).expect("port");
        let notices = || {
            (0..2)
                .map(|_| {
                    registry
                        .prepare_empty_out_notice(owner.clone(), port.clone())
                        .expect("notice capacity")
                })
                .collect()
        };
        let mut output = PendingSocketSend::admit(Arc::clone(&stats), 8).expect("ordinary output");
        let prepared = PreparedOutputSubscriptions::try_new(Arc::clone(&stats), notices())
            .expect("association capacity");
        let (quantity, unused) = prepared.commit();
        assert_eq!(quantity, 8);
        assert!(unused.is_none());
        output.written(3);
        assert!(registry.drain().is_empty());
        output.written(5);
        let delivered = registry.drain();
        assert_eq!(delivered.len(), 2);
        assert!(delivered.iter().all(|delivery| matches!(
            delivery.message,
            dreamvm_resources::socket_delivery::SocketMessage::EmptyOutQueue
        )));
        drop(output);
        assert!(registry.drain().is_empty());
        let prepared = PreparedOutputSubscriptions::try_new(Arc::clone(&stats), notices())
            .expect("zero associations");
        let (quantity, unused) = prepared.commit();
        assert_eq!(quantity, 0);
        drop(unused.expect("zero snapshot preserves unused original credits"));
        assert!(registry.drain().is_empty());
        let output = PendingSocketSend::admit(Arc::clone(&stats), 7).expect("cancelled output");
        let prepared = PreparedOutputSubscriptions::try_new(Arc::clone(&stats), notices())
            .expect("cancellation associations");
        assert_eq!(prepared.commit().0, 7);
        drop(output);
        assert_eq!(registry.drain().len(), 2);
        assert_eq!(stats.pending_output_bytes(), 0);
        let failure = registry
            .prepare_driver_failure_notice(owner.clone(), port.clone(), 1)
            .expect("original failure capacity");
        failure.commit_driver_failure(Some(erly_symbols::Atom::known("econnreset")), true, true);
        assert!(
            registry
                .drain_where_with_driver_home(|_| true.into(), Some(0))
                .is_empty(),
            "ordinary recipient membership cannot steal another driver's Home"
        );
        let failure = registry.drain_where_with_driver_home(|_| false.into(), Some(1));
        assert_eq!(
            failure.len(),
            1,
            "original Home service survives recipient absence"
        );
        assert!(matches!(&failure[0].message,
            dreamvm_resources::socket_delivery::SocketMessage::DriverFailure {
                home: 1, error: Some(reason), emit_closed: true, close_port: true,
            } if reason.as_str() == "econnreset"));
        assert!(
            registry
                .drain_where_with_driver_home(|_| true.into(), Some(1))
                .is_empty()
        );

        // The real descriptor remains writable until the original scalar queue
        // reaches zero. Its original typed weak Resource, not an inner clone,
        // owns deferred-source qualification.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind shutdown peer");
        let address = listener.local_addr().expect("shutdown peer address");
        let connect = tokio::spawn(async move { tokio::net::TcpStream::connect(address).await });
        let (stream, _) = listener.accept().await.expect("accept shutdown source");
        let mut peer = connect
            .await
            .expect("join shutdown peer")
            .expect("connect shutdown peer");
        let resource = dreamvm_resources::Resource::new_unregistered(
            SocketState::new(
                AcceptedStream::Tcp(stream),
                Some(owner.clone()),
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            )
            .expect("socket state"),
        );
        let inner = resource
            .with_value(SocketState::clone_inner)
            .expect("original socket value");
        let shutdown_stats = Arc::clone(&inner.stats);
        let mut output = PendingSocketSend::admit(Arc::clone(&shutdown_stats), 2)
            .expect("retained original output");
        let notice = registry
            .prepare_driver_failure_notice(owner.clone(), port.clone(), 1)
            .expect("shutdown failure credit");
        socket_shutdown_driver_or_defer(
            &inner,
            std::net::Shutdown::Write,
            PreparedDeferredShutdown::new(resource.downgrade(), std::net::Shutdown::Write, notice),
        )
        .expect("pending shutdown accepted");
        let subscription = registry
            .prepare_empty_out_notice(owner, port)
            .expect("zero subscription credit");
        assert_eq!(
            PreparedOutputSubscriptions::try_new(Arc::clone(&shutdown_stats), vec![subscription])
                .expect("original subscription batch")
                .commit()
                .0,
            2
        );
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wake_count = Arc::clone(&wakes);
        let terminal = Arc::clone(&inner.io_terminal);
        registry.register_waker(Arc::new(move || {
            assert!(
                !terminal
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .shutdown_wr_done,
                "output-empty publication precedes deferred shutdown syscall"
            );
            wake_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        output.written(1);
        assert!(registry.drain().is_empty());
        assert!(
            !inner
                .io_terminal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .shutdown_wr_done
        );
        let mut byte = [0];
        use tokio::io::AsyncReadExt;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), peer.read(&mut byte))
                .await
                .is_err(),
            "partial drain must not half-close the real descriptor"
        );
        output.written(1);
        assert!(
            inner
                .io_terminal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .shutdown_wr_done
        );
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_millis(500), peer.read(&mut byte))
                .await
                .expect("deferred half-close reaches real peer")
                .expect("peer EOF"),
            0
        );
        assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
        let delivered = registry.drain();
        assert_eq!(delivered.len(), 1);
        assert!(matches!(
            delivered[0].message,
            dreamvm_resources::socket_delivery::SocketMessage::EmptyOutQueue
        ));
        drop(output);
        assert_eq!(
            wakes.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "completed output retires without replay"
        );
        assert!(
            registry
                .drain_where_with_driver_home(|_| true.into(), Some(1))
                .is_empty(),
            "successful deferred syscall cancels its original failure credit"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn socket_completion_uses_captured_vm_accounting_off_thread() {
        use tokio::net::{TcpListener, TcpStream};

        let accounting = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());
        let unrelated = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local address");
        let connect = tokio::spawn(async move { TcpStream::connect(addr).await });
        let (server, _) = listener.accept().await.expect("accept");
        let client = connect.await.expect("join connect").expect("connect");

        let domain = dreamvm_term::VmIdentityDomain::new();
        let journal = dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
            tokio::sync::Notify::new(),
        ));
        let client_source = dreamvm_resources::port_profile::PortActivitySource::new(
            domain.mint_port(1).expect("client port"),
            Arc::clone(&journal),
        );
        let server_source = dreamvm_resources::port_profile::PortActivitySource::new(
            domain.mint_port(2).expect("server port"),
            journal,
        );
        // The same genuine listener accepts a command before reporting its
        // nonconnected driver state. A never-polled future publishes nothing.
        let listener_source = dreamvm_resources::port_profile::PortActivitySource::new(
            domain.mint_port(3).expect("listener port"),
            dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
                tokio::sync::Notify::new(),
            )),
        );
        let listener = ListenerState::new(
            ListenerKind::Tcp(Arc::new(listener)),
            Endpoint::Inet(addr),
            None,
            SoftOpts::default(),
            Arc::clone(&accounting),
        )
        .with_classic_activity(listener_source.clone());
        let refused = listener_send_port_command(&listener, 31);
        drop(refused);
        assert_eq!(listener_source.io_snapshot().output, 0);
        let error = listener_send_port_command(&listener, 31)
            .await
            .expect_err("listener send is not connected");
        assert_eq!(error.raw_os_error(), Some(libc::ENOTCONN));
        assert_eq!(listener_source.io_snapshot().output, 31);

        let client = SocketState::new(AcceptedStream::Tcp(client), None, Arc::clone(&accounting))
            .expect("socket state")
            .with_classic_activity(client_source.clone())
            .clone_inner();
        let server = SocketState::new(AcceptedStream::Tcp(server), None, Arc::clone(&accounting))
            .expect("socket state")
            .with_classic_activity(server_source.clone())
            .clone_inner();
        let payload = vec![0x5a; 2048];
        let command_bytes = payload.len() + 28;
        let mut framed = (payload.len() as u32).to_be_bytes().to_vec();
        framed.extend_from_slice(&payload);
        let expected = framed.len() as u64;

        // A refused host trap drops this future without polling it. Neither
        // construction nor that cancellation may publish driver accounting.
        let refused = socket_send_port_command(&client, framed.clone(), command_bytes);
        assert_eq!(client.stats.snapshot(), [0; 10]);
        assert_eq!(accounting.totals(), (0, 0));
        drop(refused);
        assert_eq!(client.stats.snapshot(), [0; 10]);
        assert_eq!(accounting.totals(), (0, 0));

        assert_eq!(client_source.io_snapshot().output, 0);
        tokio::spawn(async move {
            socket_send_port_command(&client, framed.clone(), command_bytes)
                .await
                .expect("send succeeds");
            assert_eq!(
                socket_recv(&server, framed.len())
                    .await
                    .expect("recv succeeds"),
                framed
            );
            // Exercise the production active framing callback on the same
            // real descriptor. Term messages do not use driver_output;
            // byte-output messages count their body, not a packet prefix.
            let (tx, rx) = std::sync::mpsc::channel();
            server.arm_budget(dreamvm_resources::socket_delivery::ActiveMode::True);
            assert!(
                drain_active_frames_locked(&server, b"term", &tx)
                    .await
                    .alive
            );
            assert!(matches!(
                rx.recv().expect("term event"),
                dreamvm_resources::socket_delivery::SocketMessage::FramedList(_)
            ));
            assert_eq!(server_source.io_snapshot().input, 0);
            server
                .deliver_term
                .store(0, std::sync::atomic::Ordering::Relaxed);
            assert!(
                drain_active_frames_locked(&server, b"port", &tx)
                    .await
                    .alive
            );
            assert!(matches!(
                rx.recv().expect("port event"),
                dreamvm_resources::socket_delivery::SocketMessage::PortData { .. }
            ));
            assert_eq!(server_source.io_snapshot().input, 4);
        })
        .await
        .expect("worker task succeeds");

        assert_eq!(client_source.io_snapshot().output, command_bytes as u64);
        assert_eq!(accounting.totals(), (expected, expected));
        assert_eq!(unrelated.totals(), (0, 0));
    }

    #[tokio::test]
    async fn active_once_publication_preserves_the_consumers_rearm() {
        use dreamvm_resources::socket_delivery::ActiveMode;
        use std::sync::atomic::Ordering;

        for packet in ["raw", "line", "http"] {
            let inner = loopback_inner().await;
            *inner.packet_mode.lock().expect("packet mode") = PacketMode::Named(packet.to_string());
            inner.arm_budget(ActiveMode::Once);
            let (tx, rx) = std::sync::mpsc::channel();
            let original = inner.clone();
            ACTIVE_FRAME_PUBLISHED.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    rx.try_recv()
                        .expect("the consumer receives the published frame");
                    assert_eq!(
                        original.active_budget.load(Ordering::SeqCst),
                        0,
                        "the spent credit precedes visible active-once mail"
                    );
                    original.arm_budget(ActiveMode::Once);
                }));
            });
            let bytes: &[u8] = match packet {
                "raw" => b"request",
                "line" => b"request\nnext\n",
                _ => b"GET / HTTP/1.1\r\nHost: localhost\r\n",
            };
            let outcome = drain_active_frames_locked(&inner, bytes, &tx).await;
            assert!(outcome.alive && outcome.delivered);
            assert_eq!(
                inner.active_budget.load(Ordering::SeqCst),
                1,
                "reader completion cannot overwrite the consumer's next credit"
            );
        }
    }

    #[tokio::test]
    async fn active_numeric_publication_preserves_new_mode_and_buffered_frames() {
        use dreamvm_resources::socket_delivery::ActiveMode;
        use std::sync::atomic::Ordering;

        for mode in [
            ActiveMode::Passive,
            ActiveMode::Once,
            ActiveMode::Multi(4),
            ActiveMode::True,
        ] {
            let inner = loopback_inner().await;
            *inner.packet_mode.lock().expect("packet mode") = PacketMode::Named("line".to_string());
            inner.arm_budget(ActiveMode::Multi(2));
            let (tx, rx) = std::sync::mpsc::channel();
            let rx = std::rc::Rc::new(rx);
            let consumer = std::rc::Rc::clone(&rx);
            let original = inner.clone();
            ACTIVE_FRAME_PUBLISHED.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    consumer.try_recv().expect("first published frame");
                    assert_eq!(original.active_budget.load(Ordering::SeqCst), 1);
                    original.arm_budget(mode);
                }));
            });
            assert!(
                drain_active_frames_locked(&inner, b"first\nsecond\n", &tx)
                    .await
                    .alive
            );
            let expected = if mode == ActiveMode::Once {
                0
            } else {
                active_budget_for(mode)
            };
            assert_eq!(inner.active_budget.load(Ordering::SeqCst), expected);
            if mode == ActiveMode::Once {
                assert!(
                    rx.try_recv().is_ok(),
                    "the newly granted credit serves the next frame"
                );
                assert!(inner.recv_buf.lock().await.is_empty());
            } else {
                assert!(rx.try_recv().is_err());
                assert_eq!(&*inner.recv_buf.lock().await, b"second\n");
                if mode != ActiveMode::Passive {
                    assert!(drain_active_frames_locked(&inner, &[], &tx).await.delivered);
                    assert!(rx.try_recv().is_ok());
                    assert_eq!(
                        inner.active_budget.load(Ordering::SeqCst),
                        if mode == ActiveMode::True { -1 } else { 3 }
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn failed_active_publication_closes_the_reader_without_replaying_bytes() {
        use dreamvm_resources::socket_delivery::ActiveMode;
        use std::sync::atomic::Ordering;

        for packet in ["raw", "line", "http"] {
            let inner = loopback_inner().await;
            *inner.packet_mode.lock().expect("packet mode") = PacketMode::Named(packet.to_string());
            inner.arm_budget(ActiveMode::Once);
            let (tx, rx) = std::sync::mpsc::channel();
            drop(rx);
            let bytes: &[u8] = match packet {
                "raw" => b"request",
                "line" => b"request\n",
                _ => b"GET / HTTP/1.1\r\n",
            };
            assert!(!drain_active_frames_locked(&inner, bytes, &tx).await.alive);
            assert_eq!(inner.active_budget.load(Ordering::SeqCst), 0);
            assert!(inner.recv_buf.lock().await.is_empty());
        }
    }

    /// Fast path: a passive socket with a complete `{packet, 4}` frame
    /// already buffered yields the frame synchronously; a partial frame, an
    /// active socket, and `{packet, http}` all decline (`None` -> trap as usual).
    #[tokio::test]
    async fn try_buffered_frame_extracts_only_passive_complete_frames() {
        use std::sync::atomic::Ordering;
        use tokio::net::{TcpListener, TcpStream};

        // Real loopback pair; a fresh SocketState is passive (active_budget == 0).
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let connect = tokio::spawn(async move { TcpStream::connect(addr).await });
        let (server, _) = listener.accept().await.expect("accept");
        let _client = connect.await.expect("join").expect("connect");
        let inner = SocketState::new(
            AcceptedStream::Tcp(server),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .expect("socket state")
        .clone_inner();

        // Pre-buffer one complete {packet,4} frame ("abc") + a partial next prefix.
        {
            let mut buf = inner.recv_buf.lock().await;
            buf.extend_from_slice(&[0, 0, 0, 3, b'a', b'b', b'c', 0, 0]);
        }

        // Passive + complete frame -> Some(payload); the partial remainder stays.
        assert_eq!(
            try_buffered_frame(&inner, &FrameMode::LenPrefix(4)),
            Some(b"abc".to_vec()),
            "a passive socket with a buffered frame returns it synchronously"
        );
        // Only the 2-byte partial prefix remains -> next call declines.
        assert_eq!(
            try_buffered_frame(&inner, &FrameMode::LenPrefix(4)),
            None,
            "a partial frame is not extractable -> trap for more bytes"
        );

        // Refill a complete frame (clear the 2-byte partial remainder first so it
        // does not concatenate into a different length prefix), then flip to
        // ACTIVE: the reader owns delivery, so the fast path must decline even
        // though a frame is buffered.
        {
            let mut buf = inner.recv_buf.lock().await;
            buf.clear();
            buf.extend_from_slice(&[0, 0, 0, 2, b'h', b'i']);
        }
        inner.active_budget.store(1, Ordering::SeqCst);
        assert_eq!(
            try_buffered_frame(&inner, &FrameMode::LenPrefix(4)),
            None,
            "an active socket must not race its reader task"
        );
        // Back to passive: the buffered frame is served again.
        inner.active_budget.store(0, Ordering::SeqCst);
        assert_eq!(
            try_buffered_frame(&inner, &FrameMode::LenPrefix(4)),
            Some(b"hi".to_vec())
        );

        // Http is excluded (its payload is a parsed tuple, not raw frame bytes).
        {
            let mut buf = inner.recv_buf.lock().await;
            buf.extend_from_slice(b"GET / HTTP/1.1\r\n");
        }
        assert_eq!(
            try_buffered_frame(&inner, &FrameMode::Http { binary: false }),
            None,
            "http frames are built on the trap path, not the fast path"
        );
    }

    /// `{packet, line}`: one full line per extraction, delimiter included; a
    /// buffer holding two lines yields both, then a trailing partial line stays
    /// buffered (returns `None` until more bytes arrive).
    #[test]
    fn try_extract_frame_line_splits_and_retains_partial() {
        let mut buf = b"hello\nworld\ntail".to_vec();
        let f1 = try_extract_frame(&mut buf, &FrameMode::Line, b'\n').expect("first line");
        assert_eq!(f1, b"hello\n");
        let f2 = try_extract_frame(&mut buf, &FrameMode::Line, b'\n').expect("second line");
        assert_eq!(f2, b"world\n");
        // The trailing "tail" has no newline -- not yet a frame.
        assert!(try_extract_frame(&mut buf, &FrameMode::Line, b'\n').is_none());
        assert_eq!(buf, b"tail");
    }

    /// `{packet, 2}`: strips the 2-byte big-endian length, returns exactly the
    /// payload, and retains any bytes past the frame.
    #[test]
    fn try_extract_frame_len_prefix_strips_and_retains() {
        // len=2 "AB" then a second frame's incomplete prefix byte.
        let mut buf = vec![0u8, 2, b'A', b'B', 0];
        let f = try_extract_frame(&mut buf, &FrameMode::LenPrefix(2), b'\n').expect("payload");
        assert_eq!(f, b"AB");
        // Only one prefix byte of the next frame remains -- not extractable yet.
        assert!(try_extract_frame(&mut buf, &FrameMode::LenPrefix(2), b'\n').is_none());
        assert_eq!(buf, vec![0u8]);
    }

    /// A length prefix whose payload has not fully arrived yields `None` and
    /// leaves the buffer untouched.
    #[test]
    fn try_extract_frame_len_prefix_incomplete_payload_is_none() {
        // Claims 5 bytes, only 3 present.
        let mut buf = vec![0u8, 5, b'a', b'b', b'c'];
        assert!(try_extract_frame(&mut buf, &FrameMode::LenPrefix(2), b'\n').is_none());
        assert_eq!(buf, vec![0u8, 5, b'a', b'b', b'c']);
    }

    /// A 1-byte-prefixed empty payload (`<<0>>`) is a valid zero-length frame.
    #[test]
    fn try_extract_frame_len_prefix_zero_length_frame() {
        let mut buf = vec![0u8, b'x'];
        let f = try_extract_frame(&mut buf, &FrameMode::LenPrefix(1), b'\n').expect("empty frame");
        assert_eq!(f, b"");
        assert_eq!(buf, b"x");
    }

    /// Mode mapping: raw and unframed named modes return `None`; framed modes
    /// map to their `FrameMode`.
    #[test]
    fn from_packet_mode_maps_only_framed_modes() {
        assert!(matches!(
            FrameMode::from_packet_mode(&PacketMode::DriverWord(-1)),
            Some(FrameMode::Invalid)
        ));
        assert_eq!(
            try_extract_frame_limited(&mut Vec::new(), &FrameMode::Invalid, b'\n', 0),
            Ok(None)
        );
        assert!(matches!(
            try_extract_frame_limited(&mut vec![0], &FrameMode::Invalid, b'\n', 0),
            Err(FrameError::PacketTooLarge)
        ));
        assert!(FrameMode::from_packet_mode(&PacketMode::Size(0)).is_none());
        assert!(FrameMode::from_packet_mode(&PacketMode::Named("raw".into())).is_none());
        // Unsupported prefix widths (e.g. 3) are not framed.
        assert!(FrameMode::from_packet_mode(&PacketMode::Size(3)).is_none());
        // The length-prefixed binary framings now map to their FrameMode.
        assert!(matches!(
            FrameMode::from_packet_mode(&PacketMode::Named("sunrm".into())),
            Some(FrameMode::Sunrm)
        ));
        assert!(matches!(
            FrameMode::from_packet_mode(&PacketMode::Named("tpkt".into())),
            Some(FrameMode::Tpkt)
        ));
        assert!(matches!(
            FrameMode::from_packet_mode(&PacketMode::Named("asn1".into())),
            Some(FrameMode::Asn1)
        ));
        assert!(matches!(
            FrameMode::from_packet_mode(&PacketMode::Named("cdr".into())),
            Some(FrameMode::Cdr)
        ));
        assert!(matches!(
            FrameMode::from_packet_mode(&PacketMode::Named("fcgi".into())),
            Some(FrameMode::Fcgi)
        ));
        assert!(matches!(
            FrameMode::from_packet_mode(&PacketMode::Named("line".into())),
            Some(FrameMode::Line)
        ));
        assert!(matches!(
            FrameMode::from_packet_mode(&PacketMode::Size(2)),
            Some(FrameMode::LenPrefix(2))
        ));
        // http / http_bin map to the HTTP framer with the right binary flag.
        assert!(matches!(
            FrameMode::from_packet_mode(&PacketMode::Named("http".into())),
            Some(FrameMode::Http { binary: false })
        ));
        assert!(matches!(
            FrameMode::from_packet_mode(&PacketMode::Named("http_bin".into())),
            Some(FrameMode::Http { binary: true })
        ));
    }

    // -----------------------------------------------------------------------
    // Length-prefixed framing decoders (item 2). The expected frame bytes are
    // captured from OTP 29.0.5 `gen_tcp:recv` (the differential oracle); see
    // the probe escript in the PR notes. Each decoder must return the WHOLE
    // frame the equivalent passive `recv` returns, byte-for-byte.
    // -----------------------------------------------------------------------

    /// `{packet, sunrm}`: 4-byte BE header (top bit = last-fragment marker,
    /// low 31 bits = length). The delivered frame INCLUDES the 4-byte header
    /// ("return as is"); the marker bit is not coalesced (each record is one
    /// frame). OTP capture: `<<"800000024142">>` for header 0x80000002 + "AB".
    #[test]
    fn sunrm_includes_header_and_does_not_coalesce() {
        // Record 1: marker SET, len 2, "AB". Record 2: marker CLEAR, len 3, "CDE".
        let mut buf = vec![0x80, 0, 0, 2, b'A', b'B', 0x00, 0, 0, 3, b'C', b'D', b'E'];
        let f1 = try_extract_frame(&mut buf, &FrameMode::Sunrm, b'\n').expect("first record");
        assert_eq!(f1, vec![0x80, 0, 0, 2, b'A', b'B']);
        let f2 = try_extract_frame(&mut buf, &FrameMode::Sunrm, b'\n').expect("second record");
        // Marker-clear record is STILL delivered as its own frame (OTP does not
        // coalesce fragments at the framing layer).
        assert_eq!(f2, vec![0x00, 0, 0, 3, b'C', b'D', b'E']);
        assert!(buf.is_empty());
    }

    /// `{packet, sunrm}`: an incomplete record (header present, body short)
    /// yields `None` and leaves the buffer untouched.
    #[test]
    fn sunrm_incomplete_is_none() {
        let mut buf = vec![0x80, 0, 0, 4, b'a', b'b'];
        assert!(try_extract_frame(&mut buf, &FrameMode::Sunrm, b'\n').is_none());
        assert_eq!(buf, vec![0x80, 0, 0, 4, b'a', b'b']);
    }

    /// `{packet, tpkt}`: header `03 00 LenHi LenLo`, Len includes the header.
    /// The whole packet (header + body) is returned. OTP capture:
    /// `<<"03000008504B5431">>` = `03 00 00 08` + "PKT1".
    #[test]
    fn tpkt_returns_whole_packet_including_header() {
        // Packet 1: total len 8 = header(4) + "PKT1". Packet 2: total 6 + "XY".
        let mut buf = vec![3, 0, 0, 8, b'P', b'K', b'T', b'1', 3, 0, 0, 6, b'X', b'Y'];
        let f1 = try_extract_frame(&mut buf, &FrameMode::Tpkt, b'\n').expect("packet 1");
        assert_eq!(f1, vec![3, 0, 0, 8, b'P', b'K', b'T', b'1']);
        let f2 = try_extract_frame(&mut buf, &FrameMode::Tpkt, b'\n').expect("packet 2");
        assert_eq!(f2, vec![3, 0, 0, 6, b'X', b'Y']);
        assert!(buf.is_empty());
    }

    /// `{packet, asn1}`: short-form length TLV. OTP capture: `<<"3003010203">>`
    /// = tag 0x30, length 0x03, content 01 02 03 -- whole TLV returned.
    #[test]
    fn asn1_short_form_returns_whole_tlv() {
        let mut buf = vec![0x30, 0x03, 1, 2, 3, /* trailing */ 0x99];
        let f = try_extract_frame(&mut buf, &FrameMode::Asn1, b'\n').expect("tlv");
        assert_eq!(f, vec![0x30, 0x03, 1, 2, 3]);
        assert_eq!(buf, vec![0x99]);
    }

    /// `{packet, asn1}`: long-form length (0x81 NN). OTP capture begins
    /// `3081 80 07..` = tag 0x30, length-of-length 1 byte (0x81), length 0x80
    /// (128), 128 content bytes -- total 131 bytes.
    #[test]
    fn asn1_long_form_length() {
        let mut buf = vec![0x30, 0x81, 128];
        buf.extend(std::iter::repeat_n(7u8, 128));
        let total = buf.len();
        let f = try_extract_frame(&mut buf, &FrameMode::Asn1, b'\n').expect("long-form tlv");
        assert_eq!(f.len(), total);
        assert_eq!(&f[0..3], &[0x30, 0x81, 128]);
        assert!(buf.is_empty());
    }

    /// `{packet, asn1}`: incomplete content is `None`, buffer untouched.
    #[test]
    fn asn1_incomplete_is_none() {
        let mut buf = vec![0x30, 0x05, 1, 2]; // claims 5, only 2 present
        assert!(try_extract_frame(&mut buf, &FrameMode::Asn1, b'\n').is_none());
        assert_eq!(buf, vec![0x30, 0x05, 1, 2]);
    }

    /// `{packet, cdr}`: 12-byte GIOP header + body. OTP capture:
    /// `<<"47494F50010000000000000847494F50424F4459">>` =
    /// "GIOP" + 01 00 00 00 + message_size 0x00000008 (big-endian, flags 0) +
    /// "GIOPBODY" (8 bytes). Whole message returned.
    #[test]
    fn cdr_returns_header_plus_body_big_endian() {
        let mut buf = b"GIOP".to_vec();
        buf.extend_from_slice(&[1, 0, 0, 0]); // major, minor, flags(BE), msgtype
        buf.extend_from_slice(&[0, 0, 0, 8]); // message_size = 8, big-endian
        buf.extend_from_slice(b"GIOPBODY"); // 8-byte body
        let total = buf.len();
        let f = try_extract_frame(&mut buf, &FrameMode::Cdr, b'\n').expect("giop message");
        assert_eq!(f.len(), total);
        assert_eq!(&f[0..4], b"GIOP");
        assert_eq!(&f[12..], b"GIOPBODY");
        assert!(buf.is_empty());
    }

    /// `{packet, cdr}`: little-endian message_size (flags bit 0 set).
    #[test]
    fn cdr_little_endian_message_size() {
        let mut buf = b"GIOP".to_vec();
        buf.extend_from_slice(&[1, 2, 0x01, 0]); // flags=0x01 -> little-endian
        buf.extend_from_slice(&[8, 0, 0, 0]); // message_size = 8, little-endian
        buf.extend_from_slice(b"LEBODY12");
        let f = try_extract_frame(&mut buf, &FrameMode::Cdr, b'\n').expect("le giop");
        assert_eq!(f.len(), 12 + 8);
    }

    /// `{packet, fcgi}`: 8-byte header + content, padding STRIPPED. OTP capture:
    /// `<<"0101000100070300434F4E54454E54">>` = header(8) + "CONTENT"(7); the
    /// header declares contentLength 7, paddingLength 3, but the 3 padding bytes
    /// are NOT in the delivered frame.
    #[test]
    fn fcgi_strips_padding_keeps_header_and_content() {
        let mut buf = vec![1, 1, 0, 1, 0, 7, 3, 0]; // ver,type,reqId,clen=7,pad=3,reserved
        buf.extend_from_slice(b"CONTENT"); // 7 content bytes
        buf.extend_from_slice(&[0, 0, 0]); // 3 padding bytes (stripped on delivery)
        let f = try_extract_frame(&mut buf, &FrameMode::Fcgi, b'\n').expect("fcgi record");
        // 8-byte header + 7 content bytes, padding gone.
        assert_eq!(
            f,
            vec![
                1, 1, 0, 1, 0, 7, 3, 0, b'C', b'O', b'N', b'T', b'E', b'N', b'T'
            ]
        );
        // The whole record (incl padding) was consumed off the buffer.
        assert!(buf.is_empty());
    }

    /// `{packet, fcgi}`: incomplete record (content+padding not fully arrived)
    /// yields `None` and leaves the buffer untouched.
    #[test]
    fn fcgi_incomplete_is_none() {
        let mut buf = vec![1, 1, 0, 1, 0, 7, 3, 0, b'C', b'O']; // only 2 of 7+3
        assert!(try_extract_frame(&mut buf, &FrameMode::Fcgi, b'\n').is_none());
        assert_eq!(buf.len(), 10);
    }

    /// OTP's packet parser takes its `error` branch for a complete header that
    /// can never become valid; the receive fails with `emsgsize` instead of
    /// waiting for bytes that cannot form a frame.
    #[test]
    fn complete_but_invalid_headers_are_rejected_not_awaited() {
        let cases = [
            (FrameMode::Tpkt, vec![4, 0, 0, 8, b'P', b'K', b'T', b'1']),
            (FrameMode::Cdr, b"GIOX\x01\0\0\0\0\0\0\0".to_vec()),
            (FrameMode::Fcgi, vec![2, 1, 0, 1, 0, 0, 0, 0]),
            (FrameMode::Asn1, vec![0x30, 0x85, 1, 2, 3, 4, 5]),
        ];
        for (mode, header) in cases {
            let mut buf = header.clone();
            assert_eq!(
                try_extract_frame_limited(&mut buf, &mode, b'\n', 0),
                Err(FrameError::PacketTooLarge),
                "{mode:?}"
            );
        }
        // OTP's `tlen < hlen` wrap-around protection: a declared length that
        // overflows the signed header-plus-body total is an error, not "more".
        for (mode, header) in [
            (FrameMode::Tpkt, vec![3, 0, 0, 2]),
            (FrameMode::LenPrefix(4), vec![0x7f, 0xff, 0xff, 0xfc]),
            (FrameMode::Sunrm, vec![0x7f, 0xff, 0xff, 0xfc]),
            (FrameMode::Sunrm, vec![0xff, 0xff, 0xff, 0xfc]),
            (FrameMode::Cdr, b"GIOP\x01\0\0\0\x7f\xff\xff\xf4".to_vec()),
            (FrameMode::Asn1, vec![0x30, 0x84, 0xff, 0xff, 0xff, 0xff]),
        ] {
            let mut buf = header;
            assert_eq!(
                try_extract_frame_limited(&mut buf, &mode, b'\n', 0),
                Err(FrameError::PacketTooLarge),
                "{mode:?}"
            );
        }
        let mut largest_valid = vec![0x7f, 0xff, 0xff, 0xfb];
        assert_eq!(
            try_extract_frame_limited(&mut largest_valid, &FrameMode::LenPrefix(4), b'\n', 0),
            Ok(None)
        );
        // An ASN.1 length-of-length over 4 is still "more" until its bytes arrive.
        let mut short = vec![0x30, 0x85, 1, 2];
        assert_eq!(
            try_extract_frame_limited(&mut short, &FrameMode::Asn1, b'\n', 0),
            Ok(None)
        );
        // Truncated headers wait for the rest.
        let mut partial = vec![4, 0, 0];
        assert_eq!(
            try_extract_frame_limited(&mut partial, &FrameMode::Tpkt, b'\n', 0),
            Ok(None)
        );
    }

    #[test]
    fn packet_size_rejects_declared_bodies_before_payload_arrives() {
        let cases = [
            (FrameMode::LenPrefix(2), vec![0, 4]),
            (FrameMode::Sunrm, vec![0, 0, 0, 4]),
            (FrameMode::Tpkt, vec![3, 0, 0, 8]),
            (FrameMode::Asn1, vec![0x30, 4]),
            (
                FrameMode::Cdr,
                vec![b'G', b'I', b'O', b'P', 1, 0, 0, 0, 0, 0, 0, 4],
            ),
            (FrameMode::Fcgi, vec![1, 1, 0, 1, 0, 3, 1, 0]),
        ];

        for (mode, bytes) in cases {
            let mut buf = bytes.clone();
            assert_eq!(
                try_extract_frame_limited(&mut buf, &mode, b'\n', 3),
                Err(FrameError::PacketTooLarge),
                "framing mode must reject a four-byte body from its header"
            );
            assert_eq!(buf, bytes, "size inspection must not consume input");
        }
    }

    #[test]
    fn packet_size_line_and_http_boundaries_match_otp() {
        let mut exact_without_delimiter = b"abc".to_vec();
        assert_eq!(
            try_extract_frame_limited(&mut exact_without_delimiter, &FrameMode::Line, b'\n', 3,),
            Ok(None),
            "line mode waits when exactly packet_size bytes lack a delimiter"
        );

        let mut line_too_long = b"abc\n".to_vec();
        assert_eq!(
            try_extract_frame_limited(&mut line_too_long, &FrameMode::Line, b'\n', 3),
            Err(FrameError::PacketTooLarge)
        );

        let mut http_at_limit = b"abc".to_vec();
        assert_eq!(
            try_extract_frame_limited(
                &mut http_at_limit,
                &FrameMode::Http { binary: true },
                b'\n',
                3,
            ),
            Err(FrameError::PacketTooLarge),
            "HTTP uses OTP's stricter n >= packet_size incomplete-line check"
        );
    }

    #[test]
    fn zero_packet_size_remains_unlimited() {
        let mut buf = vec![0, 4, b'a', b'b', b'c', b'd'];
        assert_eq!(
            try_extract_frame_limited(&mut buf, &FrameMode::LenPrefix(2), b'\n', 0),
            Ok(Some(b"abcd".to_vec()))
        );
    }
}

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
