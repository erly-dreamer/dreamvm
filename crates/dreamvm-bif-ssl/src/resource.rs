//! Resource types for TLS listener and socket handles.
//!
//! `TlsListenerState` wraps a `tokio::net::TcpListener` plus a
//! `tokio_rustls::TlsAcceptor` (which owns the `rustls::ServerConfig`).
//! It is stored in a `Repr::Resource` term handed back to Erlang code as the
//! opaque TLS listener handle.
//!
//! `TlsSocketState` wraps a connected TLS socket (either server-side from
//! `TlsAcceptor::accept` or client-side from `TlsConnector::connect`).  The
//! stream is split into independent read and write halves via `tokio::io::split`
//! so that `recv` and `send` on the same socket can proceed concurrently.
//! `tokio::io::split` wraps the stream in a `BiLock` that lets the read and
//! write halves interleave correctly over the one underlying stream.
//!
//! ## Client vs server sockets
//!
//! `tokio_rustls::server::TlsStream` and `tokio_rustls::client::TlsStream` are
//! distinct Rust types but both implement `AsyncRead + AsyncWrite`.  This crate
//! wraps both in `TlsStreamWrapper` (a simple two-variant enum) so that
//! `TlsSocketState` is a single type for both directions.  The session metadata
//! (`TlsSessionInfo`) and the fd dup (`socket_fd`) are captured before splitting.
//!
//! ## Design note: ownership tracking (controlling_process/2)
//!
//! `ssl:controlling_process/2` transfers the TLS socket to a fresh connection
//! process; the new owner is the target of active-mode `{ssl, Socket, Data}` /
//! `{ssl_closed, Socket}` messages.  `TlsSocketState` records the owner pid;
//! connected sockets and listeners both retain the current owner so active
//! delivery and process-exit cleanup follow a handoff.
//!
//! Both types implement `dreamvm_resources::ResourceState` via the blanket
//! impl (`Send + Sync + 'static`).  They are wrapped in
//! `dreamvm_resources::Resource<T>` and type-erased to `ResourceRef` before
//! being returned to the Erlang term universe.
//!
//! ## Socket-option access
//!
//! `TlsSocketState` stores a dup of the underlying TCP socket fd in
//! `socket_fd: Arc<OwnedFd>`.  This dup is captured before the stream is split
//! (via `AsFd::as_fd().try_clone_to_owned()`).  It is used by `ssl:setopts/2`
//! and `ssl:getopts/2` to apply and read kernel socket options synchronously via
//! `socket2::SockRef` without locking the async read/write mutexes.

use std::io;
use std::net::SocketAddr;
use std::os::unix::io::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use dreamvm_term::Pid;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
use erly_etf::Term as EtfTerm;
use rustls::ServerConfig;
use tokio::io::{ReadHalf, WriteHalf};
use tokio::net::TcpListener;
use tokio::sync::Mutex as TokioMutex;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::client::TlsStream as ClientTlsStream;
use tokio_rustls::server::StartHandshake;
use tokio_rustls::server::TlsStream as ServerTlsStream;

// ---------------------------------------------------------------------------
// TlsSessionInfo
// ---------------------------------------------------------------------------

/// Negotiated TLS session metadata captured at handshake-complete time.
///
/// Stored immutably on `TlsSocketState`; read by `ssl:connection_information/1,2`
/// and `ssl:peercert/1`. Populated for both server-side (accept) and client-side
/// (connect) sockets.
#[derive(Clone, Debug)]
pub(crate) struct TlsSessionInfo {
    /// TLS protocol version as an OTP atom string, e.g. `"tlsv1.3"`.
    pub(crate) protocol: &'static str,
    /// Negotiated cipher suite identifier from rustls.
    ///
    /// Stored as the raw `rustls::CipherSuite` variant so that `conn_info_item`
    /// can pass it through `cipher_desc()` and emit correct OTP atom values
    /// (`aes_128_gcm`, `ecdhe_rsa`, `sha256`, ...) rather than the raw debug
    /// string (`"TLS13_AES_256_GCM_SHA384"`).
    pub(crate) cipher_suite: Option<rustls::SupportedCipherSuite>,
    /// Peer certificate DER bytes, if the peer presented one.
    pub(crate) peer_cert_der: Option<Vec<u8>>,
    /// SNI hostname presented by the client (server-side) or sent by DREAM as
    /// the client (client-side). `None` when SNI was not negotiated or not
    /// available post-handshake.
    ///
    /// OTP: `{sni_hostname, SNIHostname}` from
    /// `lib/ssl/src/ssl_gen_statem.erl:connection_info/1`.
    pub(crate) sni_hostname: Option<String>,
    /// Whether this connection was established via session resumption (an
    /// abbreviated handshake reusing a TLS 1.2 session ID or a TLS 1.3
    /// session ticket / PSK) rather than a full handshake.
    ///
    /// Captured from `rustls::CommonState::handshake_kind()` at
    /// handshake-complete time: `Some(HandshakeKind::Resumed)` => `true`,
    /// any other value (`Full`, `FullWithHelloRetryRequest`, or `None` when
    /// the handshake is not yet complete) => `false`.
    ///
    /// Surfaced as the OTP-observable `{session_resumption, boolean()}` item
    /// of `ssl:connection_information/1,2`. OTP's `connection_info()` type.
    pub(crate) session_resumption: bool,
    /// `true` for a client-side socket (`ssl:connect/3,4`), `false` for a
    /// server-side socket (`ssl:transport_accept/1` + `ssl:handshake/_`).
    ///
    /// The role selects the SNI key in `ssl:connection_information/1,2`: OTP's
    /// server-side `connection_info/1` carries `{sni_hostname, SNIHostname}`,
    /// while the client side echoes the option as `{server_name_indication,
    /// SNI}` instead (and omits `sni_hostname` entirely). Verified against an
    /// OTP 29.0.5 loopback probe.
    pub(crate) is_client: bool,
}

/// Extract negotiated TLS session metadata from a `rustls::CommonState`.
///
/// `sni_hostname` is passed in separately because `CommonState` does not
/// expose it; the caller extracts it from the typed connection before
/// splitting the stream:
/// - Server-side: `ServerConnection::server_name()`.
/// - Client-side: the SNI hostname sent during `ssl:connect/3,4`.
///
/// Called at socket construction time (before the stream is split) for both
/// server-side and client-side connections.
pub(crate) fn extract_session_info(
    state: &rustls::CommonState,
    peer_cert_der: Option<Vec<u8>>,
    sni_hostname: Option<String>,
    is_client: bool,
) -> TlsSessionInfo {
    let protocol = match state.protocol_version() {
        Some(rustls::ProtocolVersion::TLSv1_3) => "tlsv1.3",
        Some(rustls::ProtocolVersion::TLSv1_2) => "tlsv1.2",
        Some(rustls::ProtocolVersion::TLSv1_1) => "tlsv1.1",
        Some(rustls::ProtocolVersion::TLSv1_0) => "tlsv1",
        _ => "unknown",
    };
    let cipher_suite = state.negotiated_cipher_suite();
    // `handshake_kind()` is `Some(Resumed)` only on an abbreviated handshake
    // (TLS 1.2 session-id reuse or a TLS 1.3 PSK/ticket resumption). `Full` /
    // `FullWithHelloRetryRequest` and a not-yet-complete handshake (`None`)
    // are all non-resumptions. OTP `{session_resumption, boolean()}`.
    let session_resumption = matches!(state.handshake_kind(), Some(rustls::HandshakeKind::Resumed));
    TlsSessionInfo {
        protocol,
        cipher_suite,
        peer_cert_der,
        sni_hostname,
        session_resumption,
        is_client,
    }
}

// ---------------------------------------------------------------------------
// Socket-option helpers via socket2
// ---------------------------------------------------------------------------
//
// `socket2::SockRef::from(fd)` borrows the `OwnedFd` via its `AsFd` impl and
// gives access to the full POSIX socket option API without unsafe code.

/// Apply `TCP_NODELAY` to a socket. Takes any `AsFd` so it applies to the
/// listen/connect socket at open time (mirroring `dreamvm_bif_inet`) as well as
/// the `OwnedFd` dup a later `setopts` uses.
///
/// OTP: `prim_inet:setopts` option `nodelay` -> `IPPROTO_TCP / TCP_NODELAY`.
pub(crate) fn socket_set_nodelay(fd: impl std::os::fd::AsFd, val: bool) {
    let _ = socket2::SockRef::from(&fd).set_nodelay(val);
}

/// Read `TCP_NODELAY` from a socket via its `OwnedFd` dup.
pub(crate) fn socket_get_nodelay(fd: &OwnedFd) -> bool {
    socket2::SockRef::from(fd).nodelay().unwrap_or(false)
}

/// Apply `SO_KEEPALIVE` to a socket (any `AsFd`; see `socket_set_nodelay`).
///
/// OTP: `prim_inet:setopts` option `keepalive` -> `SOL_SOCKET / SO_KEEPALIVE`.
pub(crate) fn socket_set_keepalive(fd: impl std::os::fd::AsFd, val: bool) {
    let _ = socket2::SockRef::from(&fd).set_keepalive(val);
}

/// Read `SO_KEEPALIVE` from a socket via its `OwnedFd` dup.
pub(crate) fn socket_get_keepalive(fd: &OwnedFd) -> bool {
    socket2::SockRef::from(fd).keepalive().unwrap_or(false)
}

/// Apply `SO_RCVBUF` (receive buffer size) to a socket (any `AsFd`; see
/// `socket_set_nodelay`). Applied at listen time to the listen fd, whose value
/// `accept(2)` copies onto each accepted socket, matching OTP.
///
/// OTP: `prim_inet:setopts` option `recbuf` -> `SOL_SOCKET / SO_RCVBUF`.
pub(crate) fn socket_set_recbuf(fd: impl std::os::fd::AsFd, size: usize) {
    let _ = socket2::SockRef::from(&fd).set_recv_buffer_size(size);
}

/// Read `SO_RCVBUF` from a socket. Linux doubles the value and clamps to
/// `net.core.rmem_max`; the returned value reflects what the kernel accepted.
pub(crate) fn socket_get_recbuf(fd: &OwnedFd) -> usize {
    socket2::SockRef::from(fd)
        .recv_buffer_size()
        .unwrap_or(4096)
}

/// Apply `SO_SNDBUF` (send buffer size) to a socket (any `AsFd`; see
/// `socket_set_nodelay`).
///
/// OTP: `prim_inet:setopts` option `sndbuf` -> `SOL_SOCKET / SO_SNDBUF`.
pub(crate) fn socket_set_sndbuf(fd: impl std::os::fd::AsFd, size: usize) {
    let _ = socket2::SockRef::from(&fd).set_send_buffer_size(size);
}

/// Read `SO_SNDBUF` from a socket.
pub(crate) fn socket_get_sndbuf(fd: &OwnedFd) -> usize {
    socket2::SockRef::from(fd)
        .send_buffer_size()
        .unwrap_or(4096)
}

// ---------------------------------------------------------------------------
// TlsListenerState
// ---------------------------------------------------------------------------

/// The live-listener cell: an `Arc<TcpListener>` behind a `std::sync::Mutex`
/// so that `tls_listener_close` can take it synchronously (no `.await`) while
/// an accept can clone the inner `Arc` under a brief lock, drop the lock, and
/// then await `accept()` on the cloned reference.
///
/// That clone is also why the cell carries `closed`. An accept parked on the
/// cloned `Arc` keeps the listening descriptor open on its own, so emptying the
/// cell does not end it: without a wakeup, `ssl:close/1` on a listen socket
/// leaves every `ssl:transport_accept/1,2` blocked in another process parked
/// forever, where OTP returns `{error, closed}` to each of them.
///
/// Mirrors `dreamvm-bif-inet::resource::ListenerShared`.
pub struct TlsListenerShared {
    /// The live listening descriptor; `None` once the listener has been closed.
    listener: std::sync::Mutex<Option<Arc<TcpListener>>>,
    /// Wakes every accept parked on this listener when it is closed.
    closed: tokio::sync::Notify,
}

impl TlsListenerShared {
    /// Wrap a bound `TcpListener` in a fresh, open cell.
    pub fn new(listener: TcpListener) -> TlsListenerCell {
        Arc::new(Self {
            listener: std::sync::Mutex::new(Some(Arc::new(listener))),
            closed: tokio::sync::Notify::new(),
        })
    }

    /// Clone the live descriptor out from under the mutex, or `None` if the
    /// listener has been closed. Never held across an `.await`.
    pub(crate) fn listener(&self) -> Option<Arc<TcpListener>> {
        self.listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The close signal an accept races against. Arm it (`Notified::enable`)
    /// *before* reading the cell, so a close landing in between is observed
    /// rather than missed: `notify_waiters` only reaches waiters already
    /// registered when it runs.
    pub(crate) fn closed(&self) -> &tokio::sync::Notify {
        &self.closed
    }
}

/// A shared, closable TLS listen socket. See [`TlsListenerShared`].
pub type TlsListenerCell = Arc<TlsListenerShared>;

/// The error a closed listener reports to an accept, in flight or not.
///
/// `NotConnected` is what the inverse-only `tls::io_error_term` maps to the atom
/// `closed`, which is what OTP's `ssl:transport_accept/1,2` answers on a listen
/// socket that was closed under it.
pub(crate) fn tls_listener_closed_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::NotConnected, "listener is closed")
}

/// Dynamic `{sni_fun, F}` state captured on a listener at `ssl:listen/2` time.
///
/// OTP calls `F(SNIHostname)` per ClientHello to pick per-connection server
/// options (`ssl_gen_statem:update_ssl_options_from_sni/2`). DREAM cannot run
/// that from inside rustls' synchronous `ResolvesServerCert::resolve`, so it
/// drives the accept with a `LazyConfigAcceptor`: pause at the ClientHello,
/// apply `F` on the VM through the native-callback handle, build the per-SNI
/// `ServerConfig`, resume (see `tls::tls_listener_accept_sni`).
///
/// All fields are `Send + Sync + 'static`: the fun rides as ETF (not a
/// non-`Send` DREAM heap term), the config + ALPN are owned/`Arc`. The listener
/// grabs a native-callback handle fresh on each on-slot `transport_accept`, so
/// the (non-`Sync`) handle is NOT stored here.
#[derive(Clone)]
pub struct SniFunState {
    /// The `sni_fun` closure captured as ETF at `ssl:listen/2` time: the
    /// `Send`-safe value the native-callback handle's fun path applies. The
    /// live DREAM closure was encoded with `dream_to_etf` on the scheduler slot.
    pub fun: EtfTerm,
    /// The listener's DEFAULT `ServerConfig`, served when `F` returns
    /// `undefined` OR the ClientHello carries no SNI (OTP: `sni_fun` is only
    /// invoked when the client sends an SNI, and `undefined` falls back to the
    /// `listen/2` default options).
    pub default_config: Arc<ServerConfig>,
    /// ALPN protocols the listener advertises, re-applied to any per-SNI
    /// `ServerConfig` built from `F`'s returned option list.
    pub alpn: Vec<Vec<u8>>,
}

/// Resource state for a bound-and-listening TLS socket.
///
/// Wraps a TCP listener together with a `TlsAcceptor` that carries the
/// `rustls::ServerConfig` (certificate + private key).  After a TCP accept
/// the acceptor drives the TLS handshake.
///
/// The `TcpListener` is stored in a `TlsListenerCell` so that `tls_listener_close`
/// can take it synchronously. The `TlsAcceptor` is stored directly in
/// `TlsListenerState` (it is an `Arc<ServerConfig>` internally -- cheap to
/// clone, never mutated).
///
/// OTP: `ssl:listen/2` -- `lib/ssl/src/ssl.erl:listen/2`.
pub struct TlsListenerState {
    /// Synchronously-lockable listener cell.
    inner: TlsListenerCell,
    /// The TLS acceptor (Arc<ServerConfig> internally). Immutable after
    /// construction; stored separately so `tls_listener_close` never touches it.
    acceptor: TlsAcceptor,
    /// The shared `ServerConfig` the acceptor was built from. Handed to
    /// `StartHandshake::into_stream` to complete a staged handshake with the
    /// listener's certificate (`TlsAcceptor` does not expose its inner config).
    config: Arc<ServerConfig>,
    /// Local address the listener is bound to, captured at construction.
    local_addr: SocketAddr,
    /// The owning process pid -- the process that called `ssl:listen/2`.
    ///
    /// `ssl:controlling_process/2` may transfer this owner. The owner-EOL sweep
    /// (`close_owned_sockets_for_owner`) uses the current value to release the
    /// listen fd if its process exits without `ssl:close/1`. `None` is used only
    /// for listeners created off a scheduler slot in unit tests.
    owner: Option<Pid>,
    /// The `binary` / `list` payload mode the listener was created with
    /// (`ssl:listen/2` opts). Inherited by each accepted socket so a passive
    /// `recv` / active-mode delivery on the server side honours the listener's
    /// configured mode -- OTP propagates the listen-socket options to the
    /// accepted connection. Default `false` (OTP's `list` default).
    binary_mode: bool,
    /// The `{active, _}` mode each accepted socket inherits from this listener.
    ///
    /// OTP's `ssl` keeps the listen socket's emulated options
    /// (`[mode, packet, active, header, packet_size]`) in an option tracker
    /// (`tls_socket:inherit_tracker/3`) and `tls_socket:accept/3` starts each
    /// accepted connection with them, so a socket accepted from a listener opened
    /// `{active, true}` -- or with NO `{active, _}`, since
    /// `default_inet_values(tls_socket_tcp)` seeds `{active, true}` -- delivers
    /// `{ssl, S, Data}` without a post-accept `setopts`. Recorded here (like the
    /// gen_tcp `ListenerState::listen_active`) so `transport_accept` / `accept`
    /// park it as the accepted socket's pending active mode. Default `True`.
    listen_active: dreamvm_resources::socket_delivery::ActiveMode,
    /// Dynamic `{sni_fun, F}` state, when the listener was created with a
    /// `sni_fun`. `None` for a static (single-cert / `sni_hosts`) listener;
    /// `Some` routes `transport_accept` through the `LazyConfigAcceptor` +
    /// per-ClientHello VM callback path (`tls::tls_listener_accept_sni`).
    sni_fun: Option<SniFunState>,
    /// VM-owned wire counters captured when the listener is constructed.
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
}

impl TlsListenerState {
    /// Wrap a `TcpListener` + `TlsAcceptor` in `TlsListenerState`, recording the
    /// owning pid.
    ///
    /// `owner` is the process that called `ssl:listen/2` (captured from the
    /// scheduler slot). `None` for off-slot construction (unit tests).
    pub fn new(
        listener: TcpListener,
        acceptor: TlsAcceptor,
        config: Arc<ServerConfig>,
        owner: Option<Pid>,
        binary_mode: bool,
        listen_active: dreamvm_resources::socket_delivery::ActiveMode,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        let local_addr = listener
            .local_addr()
            .expect("TcpListener::local_addr must succeed on a bound listener");
        Self {
            inner: TlsListenerShared::new(listener),
            acceptor,
            config,
            local_addr,
            owner,
            binary_mode,
            listen_active,
            sni_fun: None,
            io_accounting,
        }
    }

    /// Attach dynamic `{sni_fun, F}` state to this listener (builder form so the
    /// static-listener `new` callers are unchanged). Routes `transport_accept`
    /// through the per-ClientHello VM callback path.
    pub fn with_sni_fun(mut self, sni_fun: SniFunState) -> Self {
        self.sni_fun = Some(sni_fun);
        self
    }

    /// The dynamic `{sni_fun, F}` state, if this listener carries one. Cloned
    /// out on-slot at `transport_accept` and moved into the accept trap future.
    pub fn sni_fun(&self) -> Option<SniFunState> {
        self.sni_fun.clone()
    }

    /// Return the local address (bound address) of this listener.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Dup the listen fd so `ssl:getopts/2` can read socket-level options
    /// (`recbuf`, `sndbuf`, `nodelay`, `keepalive`) live off the listener,
    /// mirroring the `socket_fd` dup a connected `TlsSocketState` keeps.
    ///
    /// OTP reads these off the listen socket via `inet:getopts` in
    /// `tls_socket:get_socket_opts/3`. Returns `None` if the listener has already
    /// been closed.
    pub(crate) fn dup_listen_fd(&self) -> Option<OwnedFd> {
        use std::os::unix::io::AsFd;
        self.inner.listener()?.as_fd().try_clone_to_owned().ok()
    }

    /// Whether the listener was created in `binary` mode (`true`) or `list`
    /// mode (`false`). Inherited by accepted sockets.
    pub(crate) fn binary_mode(&self) -> bool {
        self.binary_mode
    }

    /// The `{active, _}` mode each accepted socket inherits from this listener
    /// (see the `listen_active` field). `transport_accept` / `accept` park it as
    /// the accepted socket's pending active mode so the scheduler arms the reader
    /// on trap resume.
    pub(crate) fn listen_active(&self) -> dreamvm_resources::socket_delivery::ActiveMode {
        self.listen_active
    }

    /// Return the owning process pid, if one was recorded at creation.
    pub(crate) fn owner(&self) -> Option<Pid> {
        self.owner.clone()
    }

    /// Set the listener's controlling process.
    pub(crate) fn set_owner(&mut self, owner: Pid) {
        self.owner = Some(owner);
    }

    /// The shared `ServerConfig` for completing a staged handshake accepted off
    /// this listener (`StartHandshake::into_stream`). Cloned on-slot into the
    /// paused socket's [`HandshakeConfig::Static`].
    pub(crate) fn config(&self) -> Arc<ServerConfig> {
        Arc::clone(&self.config)
    }

    /// Clone the inner `TlsListenerCell` and the `TlsAcceptor` for driving
    /// accept or close outside a `Resource::with_value` closure boundary.
    pub(crate) fn clone_inner(
        &self,
    ) -> (
        TlsListenerCell,
        TlsAcceptor,
        Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) {
        (
            Arc::clone(&self.inner),
            self.acceptor.clone(),
            Arc::clone(&self.io_accounting),
        )
    }
}

/// Close the listener synchronously via a cloned `TlsListenerCell`.
///
/// Takes the `Arc<TcpListener>` out of the cell and wakes every accept parked
/// on it; when the last `Arc` clone releases, the OS listening fd is closed.
/// This is synchronous (no `.await`). Idempotent: closing twice empties an
/// already-empty cell and wakes nobody.
///
/// The wakeup is not optional. An accept parked on a clone of the inner `Arc`
/// holds the listening descriptor open by itself, so emptying the cell alone
/// would leave it blocked on an fd no BEAM process can reach again.
///
/// OTP: `ssl:close/1` listener path -- `lib/ssl/src/ssl.erl:close/1`.
pub fn tls_listener_close(cell: &TlsListenerCell) {
    let _ = cell
        .listener
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    cell.closed.notify_waiters();
}

// ---------------------------------------------------------------------------
// CountingStream: node-wide encrypted-wire byte accounting under the TLS layer
// ---------------------------------------------------------------------------

/// An `AsyncRead + AsyncWrite` shim over the raw TCP stream that feeds the TLS
/// layer, counting every *encrypted* wire byte into the node-wide
/// `statistics(io)` aggregate (`dreamvm_resources::io_accounting`).
///
/// In C BEAM a TLS socket is a `gen_tcp` socket underneath the `ssl` app, so the
/// encrypted bytes flow through `inet_drv` and count toward `statistics(io)`. A
/// live OTP 29 oracle confirms it: a `ssl:send` of 1000 plaintext bytes advances
/// the `{output, _}` total by ~1050 -- the payload plus TLS record framing, not
/// the plaintext the application handed `ssl:send`. DREAM's TLS runs
/// `tokio-rustls` over a native tokio `TcpStream` that never touches inet's
/// `SocketInner`, so without this shim the encrypted bytes are invisible to
/// `statistics(io)`. Wrapping the `TcpStream` *below* the TLS layer counts
/// exactly what OTP counts: the ciphertext on the wire, framing included.
///
/// This is orthogonal to the per-socket plaintext byte counters for
/// `ssl:getstat/1,2` (`SocketCounters`, bumped at the send/recv chokepoints on
/// the plaintext payload): that counter is per-socket and observes plaintext;
/// this shim is the node-wide encrypted-wire counter. They never overlap, so
/// there is no double count.
pub struct CountingStream<S> {
    inner: S,
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
}

impl<S> CountingStream<S> {
    /// Wrap a raw stream so its wire bytes feed `io_accounting`.
    pub(crate) fn new(
        inner: S,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        Self {
            inner,
            io_accounting,
        }
    }
}

impl CountingStream<tokio::net::TcpStream> {
    /// The bound local address of the wrapped TCP socket.
    ///
    /// Delegated so `ServerTlsStream::get_ref().0.local_addr()` (and the
    /// client-side sibling) keep working unchanged after the wrap.
    pub(crate) fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    /// The remote peer address of the wrapped TCP socket. Delegated for the
    /// same reason as [`Self::local_addr`].
    pub(crate) fn peer_addr(&self) -> std::io::Result<SocketAddr> {
        self.inner.peer_addr()
    }
}

impl<S: std::os::unix::io::AsFd> std::os::unix::io::AsFd for CountingStream<S> {
    fn as_fd(&self) -> std::os::unix::io::BorrowedFd<'_> {
        self.inner.as_fd()
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for CountingStream<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        if let std::task::Poll::Ready(Ok(())) = &r {
            let n = buf.filled().len() - before;
            self.io_accounting.record_input(n);
        }
        r
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for CountingStream<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let r = std::pin::Pin::new(&mut self.inner).poll_write(cx, data);
        if let std::task::Poll::Ready(Ok(n)) = &r {
            self.io_accounting.record_output(*n);
        }
        r
    }

    fn poll_write_vectored(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let r = std::pin::Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        if let std::task::Poll::Ready(Ok(n)) = &r {
            self.io_accounting.record_output(*n);
        }
        r
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// The TLS layer's underlying transport in DREAM: a tokio `TcpStream` whose
/// encrypted wire bytes feed the node-wide `statistics(io)` aggregate.
pub type CountedTcp = CountingStream<tokio::net::TcpStream>;

// ---------------------------------------------------------------------------
// TlsStreamWrapper: unified server + client stream
// ---------------------------------------------------------------------------

/// Wraps either a server-side or client-side TLS stream, providing uniform
/// `AsyncRead + AsyncWrite` for the `tokio::io::split` API.
///
/// This enum exists solely to allow `tokio::io::split` to work with a single
/// type that covers both directions. It is consumed at socket construction time;
/// no enum allocation persists after the constructor returns.
pub(crate) enum TlsStreamWrapper {
    Server(ServerTlsStream<CountedTcp>),
    Client(ClientTlsStream<CountedTcp>),
}

impl tokio::io::AsyncRead for TlsStreamWrapper {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            TlsStreamWrapper::Server(s) => std::pin::Pin::new(s).poll_read(cx, buf),
            TlsStreamWrapper::Client(s) => std::pin::Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl tokio::io::AsyncWrite for TlsStreamWrapper {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            TlsStreamWrapper::Server(s) => std::pin::Pin::new(s).poll_write(cx, buf),
            TlsStreamWrapper::Client(s) => std::pin::Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            TlsStreamWrapper::Server(s) => std::pin::Pin::new(s).poll_flush(cx),
            TlsStreamWrapper::Client(s) => std::pin::Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            TlsStreamWrapper::Server(s) => std::pin::Pin::new(s).poll_shutdown(cx),
            TlsStreamWrapper::Client(s) => std::pin::Pin::new(s).poll_shutdown(cx),
        }
    }
}

// ---------------------------------------------------------------------------
// TlsSocketState (unified server + client)
// ---------------------------------------------------------------------------

/// The read half of a split `TlsStreamWrapper`.
type TlsReadHalf = ReadHalf<TlsStreamWrapper>;
/// The write half of a split `TlsStreamWrapper`.
type TlsWriteHalf = WriteHalf<TlsStreamWrapper>;

/// Internal mutable state for a TLS socket.
///
/// Unified for both server-side (accept) and client-side (connect) sockets via
/// `TlsStreamWrapper`. The stream is split into read/write halves so a parked
/// `recv` does not block a concurrent `send`. `socket_fd` is a dup of the
/// underlying TCP socket fd for synchronous socket-option access.
#[derive(Clone)]
pub(crate) struct TlsSocketInner {
    pub(crate) read_half: Arc<TokioMutex<Option<TlsReadHalf>>>,
    pub(crate) write_half: Arc<TokioMutex<Option<TlsWriteHalf>>>,
    /// Dup of the underlying TCP socket fd for synchronous socket-option
    /// access via `socket2::SockRef`. Captured before `split`.
    pub(crate) socket_fd: Arc<OwnedFd>,
    /// Broadcast half of the read-side close signal: wakes every wait parked on
    /// the read half. Fired only through [`TlsSocketInner::close_read_side`],
    /// which documents the two rules that keep it correct.
    pub(crate) shutdown: Arc<tokio::sync::Notify>,
    /// Durable half of the read-side close signal: `true` once the read half has
    /// been closed. Paired with [`Self::shutdown`], never read without it.
    pub(crate) read_closed: Arc<AtomicBool>,
    /// Byte/packet counters for `ssl:getstat/1,2`. Shared with
    /// `TlsSocketState::counters` via the same `Arc`.
    pub(crate) counters: Arc<SocketCounters>,
    /// Delivery/recv payload shape: `true` renders received bytes as a binary
    /// (`{mode, binary}` / `binary`), `false` as an Erlang charlist
    /// (`{mode, list}` / `list`). OTP's `ssl` (and `gen_tcp`) default is `list`
    /// (`lib/ssl/src/ssl.erl` `?DEFAULT_OPTIONS`, mirroring `inet_drv.c`).
    /// Read live by the active-mode reader and by passive `recv` so a mid-stream
    /// `setopts({mode, _})` takes effect on the next read -- the same convention
    /// as `dreamvm_bif_inet`'s `SocketInner::binary_mode`.
    pub(crate) binary_mode: Arc<AtomicBool>,
    /// Post-handshake control substrate for `ssl:export_key_materials/4`,
    /// `ssl:prf/5`, and `ssl:update_keys/2` -- the reader-mediated control path
    /// (Design A). These operations need the live rustls `Connection`, which
    /// `tokio::io::split` hid behind the read/write halves. The party that owns
    /// the read half (the active-mode reader task, a parked passive `recv`, or a
    /// control BIF when the socket is idle) services requests here by briefly
    /// [`ReadHalf::unsplit`]-ing the stream, running the op against the live
    /// `Connection`, and re-splitting. See [`tls_socket_control`].
    pub(crate) control: Arc<ControlChannel>,
}

impl TlsSocketInner {
    /// Publish "this socket's read side is closed" and wake every wait already
    /// parked on it.
    ///
    /// Two rules make the signal correct, and both are load-bearing:
    ///
    /// * The wake is a **broadcast** (`Notify::notify_waiters`), because a close
    ///   is a state transition every waiter must observe. More than one wait can
    ///   be registered at a time -- two `ssl:recv` calls on one socket both arm
    ///   this signal before contending for the read half -- and a single-waiter
    ///   wake would leave the rest hung.
    /// * The flag is **durable** and published **first**, because a broadcast
    ///   stores no permit for a waiter that arrives after it fires. Each waiter
    ///   arms its `Notified` *before* reading the flag, so a close landing in
    ///   that gap is caught by one of the two rather than missed by both.
    ///
    /// Callers must run this *before* contending for `read_half`. A parked
    /// receive holds that guard for its whole duration, so a close that took the
    /// lock first would queue behind the very wait it exists to end -- and
    /// because [`tls_socket_close`] is async and needs the guard itself, waking
    /// the receive is a precondition for the close completing at all, not merely
    /// a courtesy to the receiver.
    pub(crate) fn close_read_side(&self) {
        self.read_closed.store(true, Ordering::Release);
        self.shutdown.notify_waiters();
    }
}

/// The error a read-side operation owes a caller whose socket is closed.
///
/// `ErrorKind::NotConnected` is what `io_error_term` renders as OTP's
/// `{error, closed}`.
pub(crate) fn socket_closed_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::NotConnected, "socket is closed")
}

/// One RFC 5705 export request: `(label, context, wanted_length)`. `context ==
/// None` is OTP's `no_context`; `Some(bytes)` an explicit context (distinct
/// pre-TLS-1.3, identical in TLS-1.3, matching RFC 5705 as rustls implements it).
pub(crate) type ExportItem = (Vec<u8>, Option<Vec<u8>>, usize);

/// A post-handshake control operation against the live rustls `Connection`.
///
/// Built by the control BIFs (`ssl:export_key_materials/4`, `ssl:prf/5`,
/// `ssl:update_keys/2`) and serviced by whoever owns the socket's read half.
pub(crate) enum ControlOp {
    /// RFC 5705 keying-material export (`ssl:export_key_materials/4`, `prf/5`).
    /// One [`ExportItem`] per requested material.
    Export { items: Vec<ExportItem> },
    /// TLS-1.3 explicit key update (`ssl:update_keys/2`): queue a `KeyUpdate` and
    /// flush it to the wire so the peer rotates its receive keys.
    Refresh,
}

/// The result of a [`ControlOp`], sent back over the request's oneshot channel.
pub(crate) enum ControlOutcome {
    /// Exported keying material, one binary per requested triple (in order).
    Export(Vec<Vec<u8>>),
    /// A `Refresh` completed and the `KeyUpdate` was flushed.
    Refreshed,
    /// The op could not run; the `&'static str` is the OTP error atom
    /// (`"not_supported"`, `"bad_input"`, `"closed"`).
    Err(&'static str),
}

/// One queued control request: the op plus a oneshot for its result.
pub(crate) struct ControlReq {
    pub(crate) op: ControlOp,
    pub(crate) reply: oneshot::Sender<ControlOutcome>,
}

/// Per-socket control channel (Design A).
///
/// A control BIF enqueues a [`ControlReq`] and wakes the read-half owner via
/// `notify`; that owner drains and services the queue between reads. `notify` is
/// `notify_one` so a request raised in the window after the owner acquires the
/// read half but before it parks in `select!` is not lost (the permit is stored
/// and consumed on the next `notified()` poll).
pub(crate) struct ControlChannel {
    pub(crate) tx: mpsc::UnboundedSender<ControlReq>,
    pub(crate) rx: TokioMutex<mpsc::UnboundedReceiver<ControlReq>>,
    pub(crate) notify: Notify,
}

impl ControlChannel {
    fn new() -> Arc<Self> {
        let (tx, rx) = mpsc::unbounded_channel();
        Arc::new(Self {
            tx,
            rx: TokioMutex::new(rx),
            notify: Notify::new(),
        })
    }
}

/// Per-socket byte and packet counters for `ssl:getstat/1,2`.
///
/// Stored as `Arc<SocketCounters>` on `TlsSocketState` so the send/recv
/// driver tasks (which clone the `TlsSocketInner` but not the outer state)
/// can increment them concurrently with the BIF surface reading them.
///
/// OTP analogue: the `inet_drv` byte/packet stats updated on every
/// `sock_recv` / `sock_send` call (`erts/emulator/drivers/common/inet_drv.c`).
///
/// OTP `inet:stats()` counters (from `prim_inet.hrl`):
/// - `recv_oct` -- total received octets
/// - `recv_cnt` -- number of received packets (one per successful read)
/// - `recv_max` -- max single-packet size received
/// - `recv_avg` -- average packet size received (recv_oct / recv_cnt)
/// - `recv_dvi` -- mean absolute deviation of packet size; always 0 here
///   (Bandit and ThousandIsland do not consume this for decisions)
/// - `send_oct` -- total sent octets
/// - `send_cnt` -- number of send calls
/// - `send_max` -- max single-send size
/// - `send_avg` -- average send size (send_oct / send_cnt)
/// - `send_pend` -- bytes pending in the OS send buffer; always 0 here
///   (DREAM writes synchronously via tokio -- no DREAM-level pending queue)
pub struct SocketCounters {
    pub recv_oct: AtomicU64,
    pub recv_cnt: AtomicU64,
    pub recv_max: AtomicU64,
    pub send_oct: AtomicU64,
    pub send_cnt: AtomicU64,
    pub send_max: AtomicU64,
}

impl SocketCounters {
    pub fn new() -> Self {
        Self {
            recv_oct: AtomicU64::new(0),
            recv_cnt: AtomicU64::new(0),
            recv_max: AtomicU64::new(0),
            send_oct: AtomicU64::new(0),
            send_cnt: AtomicU64::new(0),
            send_max: AtomicU64::new(0),
        }
    }

    /// Record a completed receive of `n` bytes.
    pub fn record_recv(&self, n: u64) {
        self.recv_oct.fetch_add(n, Ordering::Relaxed);
        self.recv_cnt.fetch_add(1, Ordering::Relaxed);
        // Update recv_max: we use a CAS loop to track the running maximum.
        let mut current = self.recv_max.load(Ordering::Relaxed);
        while n > current {
            match self.recv_max.compare_exchange_weak(
                current,
                n,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }

    /// Record a completed send of `n` bytes.
    pub fn record_send(&self, n: u64) {
        self.send_oct.fetch_add(n, Ordering::Relaxed);
        self.send_cnt.fetch_add(1, Ordering::Relaxed);
        let mut current = self.send_max.load(Ordering::Relaxed);
        while n > current {
            match self.send_max.compare_exchange_weak(
                current,
                n,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }
}

/// The connected-socket arm of a [`TlsSocketState`]: a completed TLS
/// connection (server-side or client-side).
///
/// OTP: `ssl:send/2`, `ssl:recv/2,3`, `ssl:close/1` --
/// `lib/ssl/src/ssl.erl`.
pub(crate) struct ConnectedSocket {
    /// Shared, async-lockable socket halves + fd dup. Cheap to clone.
    inner: TlsSocketInner,
    /// Remote address, captured at construction.
    peer_addr: SocketAddr,
    /// Local address, captured at construction.
    local_addr: SocketAddr,
    /// ALPN-negotiated application protocol bytes (e.g. `b"http/1.1"`,
    /// `b"h2"`), captured from the rustls handshake state at
    /// post-handshake construction. `None` when the peer did not present
    /// an ALPN list or no protocol was negotiated. Read by
    /// `ssl:negotiated_protocol/1`.
    alpn_protocol: Option<Vec<u8>>,
    /// Negotiated TLS session metadata (protocol version, cipher suite, peer cert).
    /// Captured before the stream is split. Read by
    /// `ssl:connection_information/1,2` and `ssl:peercert/1`.
    session_info: TlsSessionInfo,
    /// The controlling process pid (target of active-mode `{ssl, _, _}`
    /// messages). `None` until assigned; `controlling_process/2` sets it.
    /// A `std::sync::Mutex` so it is readable/writable synchronously from
    /// inside a `Resource::with_value` closure.
    owner: std::sync::Mutex<Option<Pid>>,
    /// Active-mode delivery registration id in
    /// `dreamvm_resources::socket_delivery`, once a reader task is armed. See
    /// the matching field on `dreamvm_bif_inet`'s `SocketState`.
    delivery_id: std::sync::Mutex<Option<u64>>,
    /// A connect-time active-mode arm parked for the scheduler to apply on-slot.
    ///
    /// `ssl:connect` honours `{active, true | once | N}` passed at connect time,
    /// but the connect trap future runs on a tokio worker thread where the per-VM
    /// `socket_delivery` registry is not installed -- arming there lands on an
    /// unrelated fallback registry the scheduler never drains. So the connect
    /// future parks the mode here; the scheduler arms it on-slot when the trap
    /// resumes (see `tls::arm_pending_connect_active`, mirroring the gen_tcp
    /// `dreamvm_bif_inet` path). `None` for a passive (or absent-active) connect.
    pending_active: std::sync::Mutex<Option<dreamvm_resources::socket_delivery::ActiveMode>>,
    /// Per-socket byte/packet counters for `ssl:getstat/1,2`.
    ///
    /// `Arc` so the counters survive the `TlsSocketInner` clone given to the
    /// send/recv driver tasks; both the task and the BIF surface update/read
    /// the same atomic cells.
    pub(crate) counters: Arc<SocketCounters>,
}

impl ConnectedSocket {
    /// Wrap a server-side `TlsStream` in a `ConnectedSocket`.
    ///
    /// Called by `ssl:handshake/1,2,3` / `handshake_continue/2,3` (and the
    /// deprecated `ssl:accept/1,2`) once the TLS handshake completes. Captures
    /// session metadata and the fd dup before splitting.
    ///
    /// `peer_cert_der` is the DER-encoded client certificate (from
    /// `peer_certificates()` on the rustls state), if the client presented one.
    ///
    /// `owner` is captured from the scheduler slot. `None` for off-slot
    /// construction (unit tests).
    ///
    /// # Errors
    ///
    /// Returns the socket error if endpoint inspection or duplicating the
    /// descriptor retained for synchronous socket options fails.
    pub fn new(
        stream: ServerTlsStream<CountedTcp>,
        peer_addr: SocketAddr,
        peer_cert_der: Option<Vec<u8>>,
        owner: Option<Pid>,
        binary_mode: bool,
    ) -> io::Result<Self> {
        use std::os::unix::io::AsFd;
        let local_addr = stream.get_ref().0.local_addr()?;
        let alpn_protocol = stream
            .get_ref()
            .1
            .alpn_protocol()
            .map(|bytes| bytes.to_vec());
        // Capture SNI hostname from the ServerConnection before splitting.
        // `server_name()` returns the SNI name the client sent in its
        // ClientHello, if any. Absent for raw-IP or no-SNI connections.
        // OTP: `sni_hostname` field from `ssl_gen_statem:connection_info/1`.
        let sni_hostname = stream.get_ref().1.server_name().map(|s| s.to_string());
        let session_info =
            extract_session_info(stream.get_ref().1, peer_cert_der, sni_hostname, false);
        let socket_fd = Arc::new(stream.get_ref().0.as_fd().try_clone_to_owned()?);
        let (read_half, write_half) = tokio::io::split(TlsStreamWrapper::Server(stream));
        let counters = Arc::new(SocketCounters::new());
        Ok(Self {
            inner: TlsSocketInner {
                read_half: Arc::new(TokioMutex::new(Some(read_half))),
                write_half: Arc::new(TokioMutex::new(Some(write_half))),
                socket_fd,
                shutdown: Arc::new(tokio::sync::Notify::new()),
                read_closed: Arc::new(AtomicBool::new(false)),
                counters: Arc::clone(&counters),
                binary_mode: Arc::new(AtomicBool::new(binary_mode)),
                control: ControlChannel::new(),
            },
            peer_addr,
            local_addr,
            alpn_protocol,
            session_info,
            owner: std::sync::Mutex::new(owner),
            delivery_id: std::sync::Mutex::new(None),
            pending_active: std::sync::Mutex::new(None),
            counters,
        })
    }

    /// Wrap a client-side `TlsStream` in `TlsSocketState`.
    ///
    /// Called by `ssl:connect/3,4` after the TLS handshake completes.
    ///
    /// `sni_hostname` is the SNI name that was sent in the ClientHello (the
    /// host string passed to `ssl:connect/3,4`, or the `server_name_indication`
    /// override). This is the value OTP would return for the `sni_hostname`
    /// `connection_information` key. `None` when SNI was disabled.
    ///
    /// # Errors
    ///
    /// Returns the socket error if endpoint inspection or duplicating the
    /// descriptor retained for synchronous socket options fails.
    pub fn new_client(
        stream: ClientTlsStream<CountedTcp>,
        peer_addr: SocketAddr,
        owner: Option<Pid>,
        sni_hostname: Option<String>,
        binary_mode: bool,
    ) -> io::Result<Self> {
        use std::os::unix::io::AsFd;
        let local_addr = stream.get_ref().0.local_addr()?;
        let alpn_protocol = stream
            .get_ref()
            .1
            .alpn_protocol()
            .map(|bytes| bytes.to_vec());
        let peer_cert_der = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|certs| certs.first())
            .map(|cert| cert.to_vec());
        let session_info =
            extract_session_info(stream.get_ref().1, peer_cert_der, sni_hostname, true);
        let socket_fd = Arc::new(stream.get_ref().0.as_fd().try_clone_to_owned()?);
        let (read_half, write_half) = tokio::io::split(TlsStreamWrapper::Client(stream));
        let counters = Arc::new(SocketCounters::new());
        Ok(Self {
            inner: TlsSocketInner {
                read_half: Arc::new(TokioMutex::new(Some(read_half))),
                write_half: Arc::new(TokioMutex::new(Some(write_half))),
                socket_fd,
                shutdown: Arc::new(tokio::sync::Notify::new()),
                read_closed: Arc::new(AtomicBool::new(false)),
                counters: Arc::clone(&counters),
                binary_mode: Arc::new(AtomicBool::new(binary_mode)),
                control: ControlChannel::new(),
            },
            peer_addr,
            local_addr,
            alpn_protocol,
            session_info,
            owner: std::sync::Mutex::new(owner),
            delivery_id: std::sync::Mutex::new(None),
            pending_active: std::sync::Mutex::new(None),
            counters,
        })
    }

    /// Return the remote peer address for this socket.
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    /// Return the local address this socket is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Return the ALPN-negotiated protocol bytes, if any.
    pub fn alpn_protocol(&self) -> Option<Vec<u8>> {
        self.alpn_protocol.clone()
    }

    /// Return the negotiated TLS session info (protocol, cipher, peer cert).
    pub(crate) fn session_info(&self) -> &TlsSessionInfo {
        &self.session_info
    }

    /// Clone the inner socket handles for async driving outside a `with_value`
    /// closure. The clone shares the same underlying halves (clones the inner
    /// `Arc`s).
    pub(crate) fn clone_inner(&self) -> TlsSocketInner {
        self.inner.clone()
    }

    /// Return the current controlling process pid, if one has been assigned.
    pub(crate) fn owner(&self) -> Option<Pid> {
        self.owner.lock().expect("owner mutex poisoned").clone()
    }

    /// Set the controlling process pid (the target of active-mode messages).
    ///
    /// Called by `ssl:controlling_process/2` to re-target ownership.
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

    /// Park a connect-time active mode for the scheduler to arm on-slot.
    ///
    /// Called from the `ssl:connect` trap future (off-slot tokio worker), which
    /// cannot arm the reader itself; see the `pending_active` field doc.
    pub(crate) fn set_pending_active(&self, mode: dreamvm_resources::socket_delivery::ActiveMode) {
        *self
            .pending_active
            .lock()
            .expect("pending_active mutex poisoned") = Some(mode);
    }

    /// Take (and clear) the parked connect-time active mode, if any. The
    /// scheduler calls this on-slot via `tls::arm_pending_connect_active`.
    pub(crate) fn take_pending_active(
        &self,
    ) -> Option<dreamvm_resources::socket_delivery::ActiveMode> {
        self.pending_active
            .lock()
            .expect("pending_active mutex poisoned")
            .take()
    }

    /// Return a clone of the counters `Arc` for reading stats.
    pub(crate) fn counters(&self) -> Arc<SocketCounters> {
        Arc::clone(&self.counters)
    }

    /// Whether received bytes render as a binary (`true`) or a charlist
    /// (`false`). Set from the `{mode, _}` / `binary` / `list` socket option.
    pub(crate) fn binary_mode(&self) -> bool {
        self.inner
            .binary_mode
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Set the `binary` / `list` payload mode. Called from `ssl:connect`,
    /// `ssl:handshake/2,3`, and `ssl:setopts/2` on a `{mode, _}` / `binary` /
    /// `list` entry. The active-mode reader and passive `recv` read it live, so
    /// a mid-stream change takes effect on the next read.
    pub(crate) fn set_binary_mode(&self, binary: bool) {
        self.inner
            .binary_mode
            .store(binary, std::sync::atomic::Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// PausedHandshake -- the staged-handshake arm
// ---------------------------------------------------------------------------

/// How to build the `ServerConfig` that completes a staged handshake.
///
/// Captured on-slot at `transport_accept` time. `Clone` so the completing BIF
/// can lift the config out of the paused state (leaving the paused arm intact
/// until `into_stream` consumes the `StartHandshake`).
#[derive(Clone)]
pub(crate) enum HandshakeConfig {
    /// A static single-cert / `sni_hosts` listener: complete with this config.
    Static(Arc<ServerConfig>),
    /// A dynamic `{sni_fun, F}` listener: apply `F(SNIHostname)` at completion
    /// to pick the config. The non-`Send` native-callback handle is grabbed
    /// on-slot by the completing BIF, not stored here.
    SniFun(SniFunState),
}

/// A server-side handshake paused at the ClientHello.
///
/// `ssl:transport_accept/1,2` accepts the TCP connection and drives a
/// `LazyConfigAcceptor` up to the parsed ClientHello (`StartHandshake`), then
/// registers the socket in this state and hands back the handle. The TLS
/// handshake itself has NOT completed: `ssl:handshake/1,2,3` (or, after a
/// `{handshake, hello}` pause, `ssl:handshake_continue/2,3`) drives it to
/// completion via [`StartHandshake::into_stream`]; `ssl:handshake_cancel/1`
/// drops it (closing the TCP transport).
///
/// OTP: `ssl:transport_accept/1` is TCP-only and the TLS handshake happens in
/// `ssl:handshake/*` (`lib/ssl/src/ssl.erl`); DREAM reads the ClientHello
/// eagerly in `transport_accept` so `{handshake, hello}` can report the parsed
/// extensions without a further round trip.
pub(crate) struct PausedHandshake {
    /// The rustls staged-handshake state. `Some` while paused; `None` once a
    /// completion path has taken it by value to run `into_stream`.
    pub(crate) start: Option<StartHandshake<CountedTcp>>,
    /// Remote peer address, captured at TCP accept time.
    pub(crate) peer_addr: SocketAddr,
    /// Local address, captured at TCP accept time.
    pub(crate) local_addr: SocketAddr,
    /// The certificate/config source to complete the handshake with.
    pub(crate) config: HandshakeConfig,
    /// The `binary` / `list` payload mode inherited from the listener.
    pub(crate) binary_mode: bool,
    /// The `{active, _}` mode the completed socket inherits from the listener.
    pub(crate) listen_active: dreamvm_resources::socket_delivery::ActiveMode,
    /// The accepting process pid, for the owner-EOL sweep.
    pub(crate) owner: Option<Pid>,
}

/// The ClientHello fields DREAM can faithfully surface to `{handshake, hello}`.
///
/// A bounded partial of OTP's internal extension record: only the fields
/// rustls's `ClientHello` view exposes (`server_name`, `alpn`). See
/// `ssl:handshake/2,3`'s BIF doc for the exact provided-vs-omitted contract.
pub(crate) struct ClientHelloSummary {
    /// The SNI server name the client sent, if any.
    pub(crate) server_name: Option<String>,
    /// The ALPN protocol list the client offered, if any.
    pub(crate) alpn: Option<Vec<Vec<u8>>>,
}

/// The pieces a completion path moves out of a [`PausedHandshake`] to run the
/// TLS handshake to completion off-slot.
pub(crate) struct CompletionParts {
    pub(crate) start: StartHandshake<CountedTcp>,
    pub(crate) peer_addr: SocketAddr,
    pub(crate) config: HandshakeConfig,
    pub(crate) binary_mode: bool,
    pub(crate) listen_active: dreamvm_resources::socket_delivery::ActiveMode,
    pub(crate) owner: Option<Pid>,
}

// ---------------------------------------------------------------------------
// TlsSocketState (lifecycle: Handshaking -> Connected)
// ---------------------------------------------------------------------------

/// Resource state for a server-/client-side TLS socket across its lifecycle.
///
/// A handle handed back by `ssl:transport_accept` starts [`Handshaking`]; the
/// handshake-completion BIFs swap it in place to [`Connected`] WITHOUT changing
/// the resource identity, so the `T` handle recv/send/close/getopts look up by
/// `rref` stays stable across the pause->connect transition. A client-side
/// `ssl:connect` socket is born [`Connected`].
///
/// [`Handshaking`]: SocketLifecycle::Handshaking
/// [`Connected`]: SocketLifecycle::Connected
pub struct TlsSocketState {
    lifecycle: SocketLifecycle,
}

enum SocketLifecycle {
    /// A staged handshake paused at (or in flight from) the ClientHello. Boxed:
    /// the `StartHandshake` (rustls `Accepted` state) is large, and this arm is
    /// short-lived relative to the `Connected` arm every live socket carries.
    Handshaking(Box<PausedHandshake>),
    /// A completed TLS connection. Boxed to keep the enum's variants balanced
    /// (see `Handshaking`).
    Connected(Box<ConnectedSocket>),
}

impl TlsSocketState {
    /// Wrap a completed server-side `TlsStream` (handshake done).
    ///
    /// # Errors
    ///
    /// Returns the socket error reported while constructing the connected
    /// socket state.
    pub fn new(
        stream: ServerTlsStream<CountedTcp>,
        peer_addr: SocketAddr,
        peer_cert_der: Option<Vec<u8>>,
        owner: Option<Pid>,
        binary_mode: bool,
    ) -> io::Result<Self> {
        Ok(Self {
            lifecycle: SocketLifecycle::Connected(Box::new(ConnectedSocket::new(
                stream,
                peer_addr,
                peer_cert_der,
                owner,
                binary_mode,
            )?)),
        })
    }

    /// Wrap a completed client-side `TlsStream`.
    ///
    /// # Errors
    ///
    /// Returns the socket error reported while constructing the connected
    /// socket state.
    pub fn new_client(
        stream: ClientTlsStream<CountedTcp>,
        peer_addr: SocketAddr,
        owner: Option<Pid>,
        sni_hostname: Option<String>,
        binary_mode: bool,
    ) -> io::Result<Self> {
        Ok(Self {
            lifecycle: SocketLifecycle::Connected(Box::new(ConnectedSocket::new_client(
                stream,
                peer_addr,
                owner,
                sni_hostname,
                binary_mode,
            )?)),
        })
    }

    /// Wrap a paused (post-`transport_accept`, pre-handshake) socket.
    pub(crate) fn new_paused(paused: PausedHandshake) -> Self {
        Self {
            lifecycle: SocketLifecycle::Handshaking(Box::new(paused)),
        }
    }

    /// `true` once the TLS handshake has completed.
    pub(crate) fn is_connected(&self) -> bool {
        matches!(self.lifecycle, SocketLifecycle::Connected(_))
    }

    /// The connected arm. Reached only via `lookup_tls_socket` (which filters
    /// to connected sockets), so a handshaking socket here is an invariant
    /// violation.
    fn connected(&self) -> &ConnectedSocket {
        match &self.lifecycle {
            SocketLifecycle::Connected(c) => c,
            SocketLifecycle::Handshaking(_) => {
                panic!("connected-only TLS socket accessor reached a handshaking socket")
            }
        }
    }

    /// The ClientHello summary for a `{handshake, hello}` pause. `None` if the
    /// socket is connected or the `StartHandshake` was already consumed.
    pub(crate) fn client_hello_summary(&self) -> Option<ClientHelloSummary> {
        match &self.lifecycle {
            SocketLifecycle::Handshaking(p) => p.start.as_ref().map(|s| {
                let ch = s.client_hello();
                ClientHelloSummary {
                    server_name: ch.server_name().map(|n| n.to_string()),
                    alpn: ch
                        .alpn()
                        .map(|protocols| protocols.map(|proto| proto.to_vec()).collect()),
                }
            }),
            SocketLifecycle::Connected(_) => None,
        }
    }

    /// Move the staged-handshake pieces out for off-slot completion. Leaves the
    /// arm `Handshaking` with `start = None` so a lost-race second completion
    /// (or cancel) is a no-op. `None` if already connected or already taken.
    pub(crate) fn take_for_completion(&mut self) -> Option<CompletionParts> {
        match &mut self.lifecycle {
            SocketLifecycle::Handshaking(p) => {
                let start = p.start.take()?;
                Some(CompletionParts {
                    start,
                    peer_addr: p.peer_addr,
                    config: p.config.clone(),
                    binary_mode: p.binary_mode,
                    listen_active: p.listen_active,
                    owner: p.owner.clone(),
                })
            }
            SocketLifecycle::Connected(_) => None,
        }
    }

    /// Swap the lifecycle to `Connected` after the handshake completed. Keeps
    /// the resource allocation (and thus the `rref`) stable.
    pub(crate) fn install_connected(&mut self, connected: ConnectedSocket) {
        self.lifecycle = SocketLifecycle::Connected(Box::new(connected));
    }

    /// The current controlling process pid. Defined for both arms so the
    /// owner-EOL sweep reaps a paused socket owned by a dying process.
    pub(crate) fn owner(&self) -> Option<Pid> {
        match &self.lifecycle {
            SocketLifecycle::Connected(c) => c.owner(),
            SocketLifecycle::Handshaking(p) => p.owner.clone(),
        }
    }

    /// Set the controlling process pid.
    ///
    /// OTP permits `ssl:controlling_process/2` on the socket returned by
    /// `ssl:transport_accept/1,2`, before `ssl:handshake/*`. Preserve that
    /// handoff in the paused arm so handshake completion installs the new
    /// owner on the connected socket.
    pub(crate) fn set_owner(&mut self, pid: Pid) {
        match &mut self.lifecycle {
            SocketLifecycle::Connected(c) => c.set_owner(pid),
            SocketLifecycle::Handshaking(p) => p.owner = Some(pid),
        }
    }

    // --- lifecycle-wide endpoint accessors ---------------------------------

    pub fn peer_addr(&self) -> SocketAddr {
        match &self.lifecycle {
            SocketLifecycle::Connected(c) => c.peer_addr(),
            SocketLifecycle::Handshaking(p) => p.peer_addr,
        }
    }

    pub fn local_addr(&self) -> SocketAddr {
        match &self.lifecycle {
            SocketLifecycle::Connected(c) => c.local_addr(),
            SocketLifecycle::Handshaking(p) => p.local_addr,
        }
    }

    // --- connected-only delegating accessors -------------------------------

    pub fn alpn_protocol(&self) -> Option<Vec<u8>> {
        self.connected().alpn_protocol()
    }

    pub(crate) fn session_info(&self) -> &TlsSessionInfo {
        self.connected().session_info()
    }

    pub(crate) fn clone_inner(&self) -> TlsSocketInner {
        self.connected().clone_inner()
    }

    pub(crate) fn delivery_id(&self) -> Option<u64> {
        self.connected().delivery_id()
    }

    pub(crate) fn set_delivery_id(&self, id: u64) {
        self.connected().set_delivery_id(id);
    }

    pub(crate) fn set_pending_active(&self, mode: dreamvm_resources::socket_delivery::ActiveMode) {
        self.connected().set_pending_active(mode);
    }

    pub(crate) fn take_pending_active(
        &self,
    ) -> Option<dreamvm_resources::socket_delivery::ActiveMode> {
        self.connected().take_pending_active()
    }

    pub(crate) fn counters(&self) -> Arc<SocketCounters> {
        self.connected().counters()
    }

    pub(crate) fn binary_mode(&self) -> bool {
        self.connected().binary_mode()
    }

    pub(crate) fn set_binary_mode(&self, binary: bool) {
        self.connected().set_binary_mode(binary);
    }
}

/// Build an Erlang charlist (list of byte integers) from `bytes`.
///
/// The `{mode, list}` payload shape for active-mode delivery and passive
/// `recv` -- mirrors `dreamvm_bif_inet::resource::bytes_to_charlist`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn bytes_to_charlist(bytes: &[u8]) -> Term {
    let mut list = Term::nil();
    for &b in bytes.iter().rev() {
        list = Term::cons(Term::int(b as i64), list);
    }
    list
}

/// The outcome of one `select!` iteration over a socket's read half: a
/// pending control request, a completed read, or a read-side close. Returning a
/// plain value from the `select!` scopes the read future's borrow of the half to
/// the `select!` expression, so the control arm can then `take` the half to
/// `unsplit` it. See [`service_control_requests`].
enum HalfEv {
    /// The read side was closed under this reader: the active-mode reader task
    /// stops, and a parked passive `recv` ends with `{error, closed}`. Raised by
    /// [`TlsSocketInner::close_read_side`].
    Shutdown,
    /// A control request is queued; service it, then resume reading.
    Control,
    /// A read completed (or errored / hit EOF).
    Read(std::io::Result<usize>),
}

/// Run one post-handshake control op against the live rustls `Connection`,
/// consuming and returning the unsplit stream.
///
/// `export_keying_material` is read-only (`&Connection`); `refresh_traffic_keys`
/// mutates (`&mut Connection`) and only *queues* the `KeyUpdate`, so this then
/// flushes the stream to push the record onto the wire (rustls' own
/// `maybe_refresh_traffic_keys` defers the send to the next write/flush).
async fn run_control_op(
    mut stream: TlsStreamWrapper,
    op: &ControlOp,
) -> (ControlOutcome, TlsStreamWrapper) {
    use tokio::io::AsyncWriteExt;

    let outcome = match op {
        ControlOp::Export { items } => {
            let mut materials = Vec::with_capacity(items.len());
            let mut failed: Option<&'static str> = None;
            for (label, context, len) in items {
                if *len == 0 {
                    // rustls rejects a zero-length output buffer; OTP derives an
                    // empty binary. Produce it directly to match.
                    materials.push(Vec::new());
                    continue;
                }
                let out = vec![0u8; *len];
                let ctx = context.as_deref();
                let result = match &stream {
                    TlsStreamWrapper::Server(s) => {
                        s.get_ref().1.export_keying_material(out, label, ctx)
                    }
                    TlsStreamWrapper::Client(s) => {
                        s.get_ref().1.export_keying_material(out, label, ctx)
                    }
                };
                match result {
                    Ok(km) => materials.push(km),
                    Err(_) => {
                        // Handshake incomplete or bad input -- OTP's `bad_input`.
                        failed = Some("bad_input");
                        break;
                    }
                }
            }
            match failed {
                Some(reason) => ControlOutcome::Err(reason),
                None => ControlOutcome::Export(materials),
            }
        }
        ControlOp::Refresh => {
            let queued = match &mut stream {
                TlsStreamWrapper::Server(s) => s.get_mut().1.refresh_traffic_keys(),
                TlsStreamWrapper::Client(s) => s.get_mut().1.refresh_traffic_keys(),
            };
            match queued {
                Ok(()) => {
                    // Push the queued KeyUpdate onto the wire. Best-effort: the
                    // record is already queued in rustls, so a transient flush
                    // error still leaves it to go out on the next write.
                    let _ = stream.flush().await;
                    ControlOutcome::Refreshed
                }
                // rustls refuses a KeyUpdate on a pre-TLS-1.3 connection; OTP's
                // update_keys returns `{error, not_supported}` for the same.
                Err(_) => ControlOutcome::Err("not_supported"),
            }
        }
    };
    (outcome, stream)
}

/// Drain and service every queued control request, given ownership of the read
/// half. Returns the (possibly re-split) read half for the caller to restore.
///
/// The caller must own the read half (the reader task holds it as a local; a
/// parked `recv` or the idle-socket control path holds it via the read-half
/// mutex guard). Holding it is what makes this the sole party able to
/// `unsplit` and reach the `Connection`, so control ops never race a read.
async fn service_control_requests(
    mut rh: TlsReadHalf,
    write_half: &Arc<TokioMutex<Option<TlsWriteHalf>>>,
    control: &ControlChannel,
) -> TlsReadHalf {
    let mut rx = control.rx.lock().await;
    while let Ok(req) = rx.try_recv() {
        // Reclaim the write half so the stream can be unsplit. A concurrent
        // `ssl:send` waits on this guard for the duration of the op.
        let mut wg = write_half.lock().await;
        let wh = match wg.take() {
            Some(w) => w,
            None => {
                let _ = req.reply.send(ControlOutcome::Err("closed"));
                continue;
            }
        };
        let stream = rh.unsplit(wh);
        let (outcome, stream) = run_control_op(stream, &req.op).await;
        let (nrh, nwh) = tokio::io::split(stream);
        *wg = Some(nwh);
        rh = nrh;
        let _ = req.reply.send(outcome);
    }
    rh
}

/// Enqueue a post-handshake control op and await its result (Design A).
///
/// The op needs the live rustls `Connection`, reachable only by unsplitting the
/// read/write halves -- so it is serviced by whoever currently owns the read
/// half:
///
/// - **active mode**: the reader task owns the half (the mutex holds `None`);
///   it services the request between reads via its `select!`.
/// - **passive, a `recv` parked**: the parked `recv` owns the half; it services
///   the request between reads (so an infinite `recv` never wedges a control op).
/// - **passive, idle**: no one owns the half; this future acquires it directly
///   and services the request itself.
///
/// The request is enqueued once; `self_service_control` races the reply so that
/// whichever of the above applies makes progress. `notify_one` covers the
/// lost-wakeup window for the reader/`recv` cases.
pub async fn tls_socket_control(inner: &TlsSocketInner, op: ControlOp) -> ControlOutcome {
    let (reply_tx, reply_rx) = oneshot::channel();
    if inner
        .control
        .tx
        .send(ControlReq {
            op,
            reply: reply_tx,
        })
        .is_err()
    {
        return ControlOutcome::Err("closed");
    }
    // Wake a parked reader / recv so it services the request between reads.
    inner.control.notify.notify_one();

    tokio::select! {
        biased;
        r = reply_rx => r.unwrap_or(ControlOutcome::Err("closed")),
        outcome = self_service_control(inner) => outcome,
    }
}

/// The idle-socket half of [`tls_socket_control`]: try to own the read half and
/// service the queue directly. When the reader task or a parked `recv` owns the
/// half instead, this parks (the reply arrives via the other `select!` arm).
async fn self_service_control(inner: &TlsSocketInner) -> ControlOutcome {
    let mut guard = inner.read_half.lock().await;
    match guard.take() {
        Some(rh) => {
            // Passive and idle: we own the half. Service the queue (including our
            // own request, whose reply flows via its oneshot), then restore it.
            let back = service_control_requests(rh, &inner.write_half, &inner.control).await;
            *guard = Some(back);
            // Our reply is delivered over the oneshot; yield to that arm.
            std::future::pending().await
        }
        None => {
            // The reader task owns the half (active mode) and will service the
            // request via its `select!`. Yield to the reply arm.
            drop(guard);
            std::future::pending().await
        }
    }
}

/// Spawn a tokio reader task pumping the TLS socket's read half into the
/// active-mode delivery channel.
///
/// ## No mutex held across `.await`
///
/// At task start the task acquires the tokio lock *once*, takes the read half
/// out of the `Option`, and then releases the lock. From that point on the
/// task owns the half directly and loops with `tokio::select!` over
/// `shutdown.notified()` vs `read_half.read()` -- no mutex is held across any
/// `.await` in the loop. Mirrors `dreamvm-bif-inet::spawn_socket_reader`'s
/// option (b).
///
/// OTP analogue: the ssl connection process's active-mode delivery of
/// `{ssl, S, Data}` / `{ssl_closed, S}` (`lib/ssl/src/ssl_gen_statem.erl`).
pub fn spawn_tls_socket_reader(
    inner: TlsSocketInner,
    tx: std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
    waker: dreamvm_resources::socket_delivery::SocketDeliveryWaker,
    handle: &tokio::runtime::Handle,
) {
    use dreamvm_resources::socket_delivery::SocketMessage;
    use tokio::io::AsyncReadExt;

    let shutdown = Arc::clone(&inner.shutdown);
    let read_closed = Arc::clone(&inner.read_closed);
    let counters = Arc::clone(&inner.counters);
    let binary_mode = Arc::clone(&inner.binary_mode);
    let write_half = Arc::clone(&inner.write_half);
    let control = Arc::clone(&inner.control);
    handle.spawn(async move {
        // Same arm-before-check discipline a passive `recv` uses, and for the
        // same reason: the wake is a broadcast that stores no permit, so this
        // task must be a registered waiter before it reads the durable flag.
        // Arming here also covers the lock acquisition below, which would
        // otherwise queue behind a passive `recv` parked on the same half.
        let closed = shutdown.notified();
        tokio::pin!(closed);
        closed.as_mut().enable();
        if read_closed.load(Ordering::Acquire) {
            return;
        }

        // Take the read half out of the Option under a single lock acquisition.
        // After this the mutex is released and the loop runs lock-free.
        let mut read_half: TlsReadHalf = {
            let mut guard = tokio::select! {
                biased;
                () = closed.as_mut() => return, // closed before this reader started
                guard = inner.read_half.lock() => guard,
            };
            match guard.take() {
                Some(rh) => rh,
                None => return, // read half already taken (socket closed before reader started)
            }
        };

        let mut buf = vec![0u8; 4096];
        loop {
            // Race one read against the read-side close and the control channel.
            // The `select!` yields a plain `HalfEv` so the read future's borrow of
            // `read_half` ends here, letting the control arm move the half into
            // `service_control_requests` (which must `unsplit` it). Neither branch
            // holds a mutex across the read: the half is owned by this task.
            let ev = tokio::select! {
                biased;
                () = closed.as_mut() => HalfEv::Shutdown,
                _ = control.notify.notified() => HalfEv::Control,
                r = read_half.read(&mut buf) => HalfEv::Read(r),
            };
            let read_result = match ev {
                HalfEv::Shutdown => break,
                HalfEv::Control => {
                    // Service post-handshake control requests (export/update_keys)
                    // between reads, then resume. The reader is the sole owner of
                    // the read half in active mode, so it is the only party able to
                    // reach the live `Connection`.
                    read_half = service_control_requests(read_half, &write_half, &control).await;
                    continue;
                }
                HalfEv::Read(r) => r,
            };
            match read_result {
                Ok(0) => {
                    let _ = tx.send(SocketMessage::Closed);
                    // Wake a parked scheduler so it drains this close promptly
                    // (the active-mode delivery wakeup seam) -- mirrors the
                    // gen_tcp reader in `dreamvm_bif_inet::resource`.
                    waker.wake();
                    break;
                }
                Ok(n) => {
                    counters.record_recv(n as u64);
                    // Render the payload per the live socket mode: a binary in
                    // `{mode, binary}`, an Erlang charlist in `{mode, list}`
                    // (OTP's `ssl` default). List mode carries RAW BYTES
                    // (`FramedList`) so the charlist is consed in-slot at delivery
                    // (GC-reclaimable) rather than off-slot here on the reader task,
                    // exactly as `dreamvm_bif_inet`'s reader does for
                    // list-mode `gen_tcp`.
                    let msg = if binary_mode.load(std::sync::atomic::Ordering::Relaxed) {
                        SocketMessage::Data(buf[..n].to_vec())
                    } else {
                        SocketMessage::FramedList(buf[..n].to_vec())
                    };
                    if tx.send(msg).is_err() {
                        break;
                    }
                    // Wake a parked scheduler so it drains the freshly-decrypted
                    // bytes promptly. Without this a buffered TLS read landing on
                    // the reactor thread while the scheduler is parked idle
                    // (`park_for_io`) waits out the bounded re-poll, stalling
                    // timing-sensitive `{ssl, once}` protocols (ssh handshakes
                    // over TLS-wrapped transports). Same seam as gen_tcp.
                    waker.wake();
                }
                Err(e) => {
                    let reason = match e.kind() {
                        std::io::ErrorKind::ConnectionReset => "econnreset",
                        std::io::ErrorKind::ConnectionAborted => "econnaborted",
                        std::io::ErrorKind::TimedOut => "etimedout",
                        _ => "closed",
                    }
                    .to_string();
                    let _ = tx.send(SocketMessage::Error(reason));
                    waker.wake();
                    break;
                }
            }
        }
        // `read_half` drops here; this closes the read side.
    });
}

/// Send bytes via a cloned `TlsSocketInner` arc.
///
/// OTP: `ssl:send/2` -- `lib/ssl/src/ssl.erl:send/2`.
pub async fn tls_socket_send(inner: &TlsSocketInner, data: Vec<u8>) -> Result<(), std::io::Error> {
    use tokio::io::AsyncWriteExt;
    let n = data.len();
    let mut wh = inner.write_half.lock().await;
    match &mut *wh {
        Some(s) => {
            s.write_all(&data).await?;
            inner.counters.record_send(n as u64);
            Ok(())
        }
        None => Err(socket_closed_error()),
    }
}

/// Receive bytes via a cloned `TlsSocketInner` arc.
///
/// - `length == 0`: block until some data arrives, then drain buffered bytes.
/// - `length > 0`: read exactly `length` bytes.
///
/// A close arriving while this is parked ends it with `{error, closed}`, which
/// is also what lets that close finish: see [`TlsSocketInner::close_read_side`].
///
/// OTP: `ssl:recv/2,3` -- `lib/ssl/src/ssl.erl:recv/2,3`.
pub async fn tls_socket_recv(
    inner: &TlsSocketInner,
    length: usize,
) -> Result<Vec<u8>, std::io::Error> {
    use tokio::io::AsyncReadExt;

    // Arm the close signal BEFORE reading the durable flag, and before touching
    // the read half at all. A close landing between these two statements is
    // caught by the flag; one landing after them is caught by the broadcast.
    // See `TlsSocketInner::close_read_side` for why both halves are needed.
    let closed = inner.shutdown.notified();
    tokio::pin!(closed);
    closed.as_mut().enable();
    if inner.read_closed.load(Ordering::Acquire) {
        return Err(socket_closed_error());
    }

    // Hold the read-half guard for the whole recv so concurrent recvs serialize
    // (as before). While parked on a read we also `select!` over the control
    // channel: a queued `ssl:export_key_materials` / `update_keys` is serviced
    // between reads by briefly taking the half out, so even an infinite `recv`
    // never wedges a control op (Design A). `read` is cancel-safe, so dropping
    // the read future to service control loses no bytes.
    //
    // The close signal races the guard ACQUISITION as well as the read, so a
    // second receive queued behind a parked first one learns about the close
    // directly rather than only via the mutex handoff. `tls_socket_close` wants
    // this same guard, so every party that can hold or queue for it has to be
    // reachable by the signal or the close cannot finish.
    let mut guard = tokio::select! {
        biased;
        () = closed.as_mut() => return Err(socket_closed_error()),
        guard = inner.read_half.lock() => guard,
    };
    if guard.is_none() {
        return Err(socket_closed_error());
    }

    if length == 0 {
        // First read blocks until at least one byte (or EOF) arrives, servicing
        // control requests while parked.
        let mut out = vec![0u8; 4096];
        let n = loop {
            let ev = {
                let rh = guard.as_mut().expect("read half present");
                tokio::select! {
                    biased;
                    () = closed.as_mut() => HalfEv::Shutdown,
                    _ = inner.control.notify.notified() => HalfEv::Control,
                    r = rh.read(&mut out) => HalfEv::Read(r),
                }
            };
            match ev {
                HalfEv::Control => {
                    let rh = guard.take().expect("read half present");
                    let back =
                        service_control_requests(rh, &inner.write_half, &inner.control).await;
                    *guard = Some(back);
                }
                HalfEv::Read(r) => break r?,
                // The socket was closed under this receive. Ending here is what
                // releases the read-half guard `tls_socket_close` is waiting on.
                HalfEv::Shutdown => return Err(socket_closed_error()),
            }
        };
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed",
            ));
        }
        out.truncate(n);

        // Drain any further bytes the TLS stream has already decrypted into its
        // plaintext buffer. A zero-duration timeout polls the read once: ready
        // bytes are appended, a pending read (no more buffered data) ends the
        // drain without waiting on the network. No control servicing here -- the
        // drain never parks, and any request raised meanwhile is picked up once
        // this recv releases the read half.
        let mut chunk = vec![0u8; 4096];
        loop {
            let rh = guard.as_mut().expect("read half present");
            match tokio::time::timeout(std::time::Duration::ZERO, rh.read(&mut chunk)).await {
                Ok(Ok(0)) => break, // EOF -- nothing more buffered.
                Ok(Ok(m)) => out.extend_from_slice(&chunk[..m]),
                Ok(Err(e)) => return Err(e), // Real read error.
                Err(_elapsed) => break,      // No more immediately-ready bytes.
            }
        }
        inner.counters.record_recv(out.len() as u64);
        Ok(out)
    } else {
        // Read exactly `length` bytes, servicing control between reads. Manual
        // loop over cancel-safe `read` (not `read_exact`, which is not
        // cancel-safe under `select!`).
        let mut buf = vec![0u8; length];
        let mut filled = 0;
        while filled < length {
            let ev = {
                let rh = guard.as_mut().expect("read half present");
                tokio::select! {
                    biased;
                    () = closed.as_mut() => HalfEv::Shutdown,
                    _ = inner.control.notify.notified() => HalfEv::Control,
                    r = rh.read(&mut buf[filled..]) => HalfEv::Read(r),
                }
            };
            match ev {
                HalfEv::Control => {
                    let rh = guard.take().expect("read half present");
                    let back =
                        service_control_requests(rh, &inner.write_half, &inner.control).await;
                    *guard = Some(back);
                }
                HalfEv::Read(r) => {
                    let m = r?;
                    if m == 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "connection closed",
                        ));
                    }
                    filled += m;
                }
                // The socket was closed under this receive. Ending here is what
                // releases the read-half guard `tls_socket_close` is waiting on.
                HalfEv::Shutdown => return Err(socket_closed_error()),
            }
        }
        inner.counters.record_recv(length as u64);
        Ok(buf)
    }
}

/// Close a TLS socket via a cloned `TlsSocketInner` arc.
///
/// Genuinely async: `WriteHalf::shutdown().await` sends the TLS close_notify
/// alert over the network before dropping the stream halves.
///
/// This is called via `trap_io` from the BIF body and via `handle.spawn`
/// (fire-and-forget) from the owner-EOL sweep, so it is never driven with
/// `block_on` from a synchronous context.
///
/// OTP: `ssl:close/1` -> `ssl_gen_statem:close/2` --
/// `lib/ssl/src/ssl.erl:close/1`.
pub async fn tls_socket_close(inner: &TlsSocketInner) {
    use tokio::io::AsyncWriteExt;
    // End every wait already parked on the read half BEFORE contending for that
    // half's lock. This is not merely courtesy to the receiver: the final step
    // of this function takes the read-half guard a parked `ssl:recv` holds for
    // its whole duration, so without this the close queues behind the very wait
    // it exists to end and neither ever finishes.
    inner.close_read_side();
    // Fail any queued post-handshake control requests: once the halves drop, no
    // party can reach the `Connection` to service them, so a caller parked on
    // `tls_socket_control` would otherwise hang. Draining here replies `closed`.
    {
        let mut rx = inner.control.rx.lock().await;
        while let Ok(req) = rx.try_recv() {
            let _ = req.reply.send(ControlOutcome::Err("closed"));
        }
    }
    // Shut down the write half to emit close_notify, then take both halves so
    // the underlying stream drops (closing the TCP fd). This is the
    // deterministic drop-hook path; an implicit drop of the last `Arc` clone of
    // either half achieves the fd close on its own.
    if let Some(mut s) = inner.write_half.lock().await.take() {
        // Best-effort shutdown; ignore errors (socket may already be gone).
        let _ = s.shutdown().await;
    }
    // Drain any unread inbound before the fd drops -- otherwise `close(2)` on a
    // socket with data still in the kernel receive queue emits an RST instead of
    // a clean FIN, truncating the tail of the peer's inbound stream (#56).
    drain_socket_rx(&inner.socket_fd);
    let _ = inner.read_half.lock().await.take();
}

/// Discard whatever is sitting unread in a TLS socket's kernel receive queue,
/// so a subsequent `close(2)` on the fd sends a clean FIN rather than an RST.
///
/// A write-only TLS peer never calls `ssl:recv`, so the post-handshake control
/// records the other end sends -- notably the TLS 1.3 `NewSessionTicket` --
/// accumulate unread in the kernel receive buffer. Linux resets (RST) a socket
/// closed while unread receive data remains, and that RST races the peer's
/// reader: any bytes the peer has not yet drained from *its* receive buffer are
/// discarded with the connection. Under a slow/co-resident reader this silently
/// truncates a bulk stream by the last record(s) in flight; against a fast peer
/// it is invisible (the peer drained first). OTP's TLS connection process reads
/// the transport continuously, so its inbound queue is empty at close and the
/// FIN is always clean -- DREAM's passive socket has no background reader, so it
/// drains here to match.
///
/// Non-blocking and bounded: consume what is immediately available and stop. The
/// fd is a tokio socket (always non-blocking; the dup shares the open file
/// description), and `MSG_DONTWAIT` guarantees the `recv` never parks even if
/// that assumption ever breaks. On a realistic workload the tickets are long
/// since delivered by close time, so a single pass clears the queue.
fn drain_socket_rx(fd: &OwnedFd) {
    // MSG_DONTWAIT: force a non-blocking receive regardless of the fd's flags.
    const MSG_DONTWAIT: i32 = 0x40;
    let sock = socket2::SockRef::from(fd);
    let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 8192];
    // Bound the loop so a peer streaming into the half-closed socket cannot spin
    // us indefinitely; 64 * 8 KiB drains far more than any ticket flight.
    for _ in 0..64 {
        match sock.recv_with_flags(&mut buf, MSG_DONTWAIT) {
            Ok(0) => break,    // peer FIN -- nothing more to drain.
            Ok(_) => continue, // discarded a chunk; keep draining.
            Err(_) => break,   // WouldBlock (queue empty) or a hard error.
        }
    }
}

/// The direction(s) an `ssl:shutdown/2` request closes.
#[derive(Clone, Copy)]
pub enum ShutdownHow {
    /// Close the read side; writing remains possible.
    Read,
    /// Close the write side (emits the TLS close_notify alert); reading remains
    /// possible.
    Write,
    /// Close both directions.
    ReadWrite,
}

/// Shut down one or both directions of a TLS socket via a cloned
/// `TlsSocketInner` arc, leaving the socket resource itself in the table.
///
/// `ssl:shutdown(Socket, write)` shuts the write side but keeps the socket
/// readable (OTP: `ssl_gen_statem:shutdown`). `read_write` additionally emits
/// the TLS close_notify alert before the transport shutdown. `read` closes the
/// read side only.
///
/// Unlike [`tls_socket_close`], this does not remove the socket from the
/// delivery/lookup tables: OTP's `shutdown/2` is direction-scoped and the
/// socket term stays valid (the still-open direction remains usable). The
/// caller drops the socket via `ssl:close/1` (or owner-EOL) when fully done.
///
/// Genuinely async (`WriteHalf::shutdown().await` sends close_notify), so it is
/// driven via `trap_io`, never `block_on`.
///
/// OTP: `ssl:shutdown/2` delegates to `ssl_gen_statem:shutdown/2`.
pub async fn tls_socket_shutdown(inner: &TlsSocketInner, how: ShutdownHow) {
    use tokio::io::AsyncWriteExt;
    match how {
        ShutdownHow::Read => {
            // End every wait parked on the read half, then drop the half so the
            // read direction is closed; leave the write half intact. Signalling
            // first is mandatory for the same reason as in `tls_socket_close`:
            // the `take` below wants the guard a parked `ssl:recv` is holding.
            inner.close_read_side();
            let _ = inner.read_half.lock().await.take();
        }
        ShutdownHow::Write => {
            // Shut down the write half: `WriteHalf::shutdown().await` emits the
            // TLS close_notify alert. Leave the read half so the peer's data is
            // still readable.
            if let Some(mut s) = inner.write_half.lock().await.take() {
                let _ = s.shutdown().await;
            }
        }
        ShutdownHow::ReadWrite => {
            // Both directions: emit close_notify on the write side and end the
            // read side. This is the same effect as a full close but without
            // removing the socket from the tables.
            inner.close_read_side();
            if let Some(mut s) = inner.write_half.lock().await.take() {
                let _ = s.shutdown().await;
            }
            let _ = inner.read_half.lock().await.take();
        }
    }
}

#[cfg(test)]
mod drain_close_tests {
    //! Deterministic regression for #56: a socket closed with unread data in its
    //! kernel receive queue emits an RST (not a FIN), and that RST truncates the
    //! tail of what the peer has not yet drained. [`drain_socket_rx`] -- the
    //! [`tls_socket_close`] step -- empties the receive queue first so `close(2)`
    //! sends a clean FIN and the peer receives the whole stream.
    //!
    //! This exercises the raw kernel behaviour directly over a loopback TCP pair
    //! (no TLS), because the truncation is a socket-teardown property, not a rustls
    //! one: the TLS 1.3 `NewSessionTicket` a write-only `ssl` client never reads is
    //! just one instance of "unread receive data at close". Controlling the socket
    //! buffers here (large send buffer on the closing side, tiny receive buffer on
    //! the peer, peer not reading) makes the unacked-tail race that the live
    //! `subsys_tls` workload only hits under scheduler contention DETERMINISTIC.

    use super::drain_socket_rx;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::AsFd;
    use std::time::Duration;

    /// One transfer: the "closing" side queues a bulk payload the peer has not
    /// read (so it sits unacked in the send buffer), holds unread inbound from
    /// the peer (the "ticket"), then closes -- optionally draining its receive
    /// queue first. Returns how many payload bytes the peer manages to read
    /// before EOF/reset, plus how many the closing side had queued.
    fn transfer(drain: bool) -> (usize, usize) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let mut closing = TcpStream::connect(addr).expect("connect");
        let (mut peer, _) = listener.accept().expect("accept");

        // Tiny receive buffer on the peer so its advertised window closes early:
        // once it is full (and the peer is not reading) the closing side's
        // remaining payload stays UNACKED in its own send buffer -- the state an
        // RST discards. A large send buffer on the closing side lets it queue that
        // tail without blocking.
        socket2::SockRef::from(&peer)
            .set_recv_buffer_size(64 * 1024)
            .expect("set recv buffer");
        let cs = socket2::SockRef::from(&closing);
        cs.set_send_buffer_size(512 * 1024)
            .expect("set send buffer");

        // The peer sends a few unread bytes to the closing side (the "ticket").
        peer.write_all(&[0xABu8; 256]).expect("peer writes ticket");
        peer.flush().ok();

        // Give the ticket a moment to land in the closing side's receive queue.
        std::thread::sleep(Duration::from_millis(50));

        // The closing side fills its send buffer with a payload the peer never
        // reads. Non-blocking so we never park: whatever the kernel accepts is the
        // unacked tail that an RST would drop.
        closing.set_nonblocking(true).expect("nonblocking");
        let payload = vec![0x5Au8; 2 * 1024 * 1024];
        let mut queued = 0usize;
        while queued < payload.len() {
            match closing.write(&payload[queued..]) {
                Ok(0) => break,
                Ok(n) => queued += n,
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        // Must have queued more than the peer's window can hold, so an RST would
        // leave an unacked tail to drop.
        assert!(
            queued > 128 * 1024,
            "test setup: only {queued} bytes queued"
        );

        if drain {
            // The fix: consume the unread inbound so close() sends a FIN, not RST.
            let fd = closing
                .as_fd()
                .try_clone_to_owned()
                .expect("dup closing fd");
            drain_socket_rx(&fd);
        }
        // Close the fd.
        drop(closing);

        // The peer now drains everything the connection still delivers. A clean
        // FIN lets the orphaned socket flush its whole send buffer as the window
        // reopens; an RST resets the connection and the unread tail is lost.
        peer.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut got = 0usize;
        let mut buf = [0u8; 65536];
        loop {
            match peer.read(&mut buf) {
                Ok(0) => break, // clean EOF (FIN)
                Ok(n) => got += n,
                Err(_) => break, // connection reset / timeout
            }
        }
        (got, queued)
    }

    /// Draining the receive queue before close delivers the whole stream; without
    /// it, the unread-inbound RST truncates the peer's view. The `assert` on the
    /// no-drain arm is what would fail if [`tls_socket_close`] stopped draining.
    #[test]
    fn drain_before_close_prevents_rst_truncation() {
        let (with_drain, queued_d) = transfer(true);
        assert_eq!(
            with_drain, queued_d,
            "drained close must deliver every queued byte (clean FIN); got {with_drain} of {queued_d}"
        );

        let (without_drain, queued_n) = transfer(false);
        assert!(
            without_drain < queued_n,
            "close with unread inbound must RST-truncate the peer (got all {without_drain} \
             of {queued_n} bytes -- the RST did not fire, so the regression guard is blind)"
        );
    }
}
