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

// The descriptor, readiness and owned/prebound disposition live once. Both
// halves below lend the original selection rather than an independent fd.
pub(crate) type SocketDescriptor = crate::socket_descriptor::ClassicSocket;
impl SocketDescriptor {
    pub(crate) fn shutdown(&self, how: std::net::Shutdown) -> std::io::Result<()> {
        self.descriptor().shutdown(how)
    }
    pub(super) fn shutdown_terminal(&self, how: std::net::Shutdown) -> std::io::Result<()> {
        if self.prebound() {
            Ok(())
        } else {
            self.shutdown(how)
        }
    }
    pub(crate) fn apply_option(
        &self,
        option: &crate::tcp::ConnectKernelOpt,
    ) -> std::io::Result<()> {
        option.apply_external(self.descriptor())
    }
    pub(crate) fn raw_getopt_buffer(
        &self,
        level: i32,
        name: i32,
        bytes: Vec<u8>,
    ) -> std::io::Result<Vec<u8>> {
        crate::raw_sockopt::raw_getsockopt_buffer_ordinal(self.as_raw_fd(), level, name, bytes)
    }
    #[cfg(not(feature = "getopts-requested-kernel"))]
    pub(crate) fn kernel_opts(&self) -> KernelOptSnapshot {
        read_external_kernel_opts(
            self.descriptor(),
            #[cfg(feature = "getopts-requested-kernel")]
            KernelOptMask(u32::MAX),
        )
    }
    #[cfg(feature = "getopts-requested-kernel")]
    pub(crate) fn requested_kernel_opts(&self, mask: KernelOptMask) -> KernelOptSnapshot {
        read_external_kernel_opts(self.descriptor(), mask)
    }
    pub(super) fn abortive(&self) -> bool {
        crate::raw_sockopt::read_linger_ordinal(self.as_raw_fd())
            .is_ok_and(|(enabled, seconds)| enabled && seconds == 0)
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

/// A read half lending the original driver's selection and current TCP role.
pub(crate) struct OwnedReadHalf {
    pub(super) socket: Arc<SocketDescriptor>,
    pub(super) role: Arc<std::sync::Mutex<TcpRole>>,
}
impl OwnedReadHalf {
    pub(crate) fn poll_current_input(
        &mut self,
        cx: &mut Context<'_>,
        bytes: &mut [u8],
    ) -> Poll<std::io::Result<crate::ClassicTcpInputEvent>> {
        let role_guard = self.role.lock().expect("TCP role mutex poisoned");
        let role = *role_guard;
        // Keep the role guard through the synchronous descriptor callback.
        // FDOPEN and input use the same role -> selection lock order.
        self.socket.poll_selected_input(
            cx,
            matches!(
                role,
                TcpRole::Accepting | TcpRole::MultiAccepting | TcpRole::Connected
            ),
            |descriptor| match role {
                TcpRole::Accepting | TcpRole::MultiAccepting => descriptor
                    .accept()
                    .map(|socket| crate::ClassicTcpInputEvent::Accepted(socket.into())),
                TcpRole::Connected => {
                    nix::sys::socket::recv(descriptor.0, bytes, nix::sys::socket::MsgFlags::empty())
                        .map(crate::ClassicTcpInputEvent::Bytes)
                        .map_err(|error| std::io::Error::from_raw_os_error(error as i32))
                }
                TcpRole::Open | TcpRole::Listening | TcpRole::Connecting => {
                    Err(std::io::ErrorKind::WouldBlock.into())
                }
            },
        )
    }
}
impl AsyncRead for OwnedReadHalf {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        // This is a synchronous poll, not a guard held across suspension.
        // SETOPTS may hold option_callback before role; neither input nor
        // descriptor replacement takes that callback lock while holding role.
        let role = self.role.lock().expect("TCP role mutex poisoned");
        let length = std::task::ready!(poll_retrying_transient(cx, |cx| self
            .socket
            .poll_read_when(cx, buf.initialize_unfilled(), *role == TcpRole::Connected)))?;
        buf.advance(length);
        Poll::Ready(Ok(()))
    }
}

/// Independent write serialization over that same selected descriptor.
pub(crate) struct OwnedWriteHalf {
    pub(super) socket: Arc<SocketDescriptor>,
    pub(super) role: Arc<std::sync::Mutex<TcpRole>>,
    pub(super) closed: Arc<std::sync::atomic::AtomicBool>,
}
impl OwnedWriteHalf {
    pub(super) fn poll_queued_write(
        &mut self,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let role = self.role.lock().expect("TCP role mutex poisoned");
        self.socket
            .poll_queued_write(cx, bytes, *role == TcpRole::Connected)
    }

    pub(super) fn try_write(&self, buf: &[u8]) -> std::io::Result<usize> {
        let role = self.role.lock().expect("TCP role mutex poisoned");
        if *role != TcpRole::Connected {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        self.socket.try_write(buf)
    }
}
impl Drop for OwnedWriteHalf {
    fn drop(&mut self) {
        if self.closed.load(std::sync::atomic::Ordering::Acquire)
            && !self.socket.prebound()
            && !self.socket.abortive()
        {
            let _ = self.socket.shutdown(std::net::Shutdown::Write);
        }
    }
}
impl AsyncWrite for OwnedWriteHalf {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let role = self.role.lock().expect("TCP role mutex poisoned");
        self.socket.poll_write(cx, buf, *role == TcpRole::Connected)
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(self.socket.shutdown(std::net::Shutdown::Write))
    }
}

/// A freshly connected or accepted classic stream, before it is split into
/// halves and wrapped in a [`SocketState`].
pub(crate) enum AcceptedStream {
    External(Arc<crate::socket_descriptor::ClassicSocket>),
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
    External(Arc<crate::socket_descriptor::ClassicSocket>),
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

    #[cfg(not(feature = "getopts-requested-kernel"))]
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
