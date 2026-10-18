//! Socket descriptors, read and write halves, accepted streams and endpoints.

use super::*;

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

    pub(super) fn shutdown_terminal(&self, how: std::net::Shutdown) -> std::io::Result<()> {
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
pub(super) fn poll_retrying_transient<T>(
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
pub(super) enum WriteHalfKind {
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
pub(crate) struct OwnedWriteHalf(pub(super) Option<WriteHalfKind>);

impl OwnedWriteHalf {
    pub(super) fn tcp(half: TcpOwnedWriteHalf) -> Self {
        Self(Some(WriteHalfKind::Tcp(half)))
    }

    pub(super) fn unix(half: UnixOwnedWriteHalf) -> Self {
        Self(Some(WriteHalfKind::Unix(half)))
    }
}

impl OwnedWriteHalf {
    /// Write without waiting. Variants without a non-blocking write report
    /// `WouldBlock`, which sends the caller down the waiting path.
    pub(super) fn try_write(&self, buf: &[u8]) -> std::io::Result<usize> {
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

pub(super) fn write_half_gone() -> std::io::Error {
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

    pub(super) fn owned_fd(&self) -> Option<BorrowedFd<'_>> {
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
pub(super) const SUN_PATH_BYTES: usize = 108;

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
    pub(super) fn kernel_opts(&self) -> KernelOptSnapshot {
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
    pub(super) fn requested_kernel_opts(&self, mask: KernelOptMask) -> KernelOptSnapshot {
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
