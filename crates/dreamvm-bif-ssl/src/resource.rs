//! Resource types for TLS listener and socket handles.
//!
//! `TlsListenerState` wraps a `tokio::net::TcpListener` plus a
//! `tokio_rustls::TlsAcceptor` (which owns the `rustls::ServerConfig`).
//! It is stored in a `Repr::Resource` term handed back to Erlang code as the
//! opaque TLS listener handle.
//!
//! `TlsSocketState` wraps a `tokio_rustls::server::TlsStream<TcpStream>` --
//! the connected, post-handshake TLS socket.  The stream is split into
//! independent read and write halves via `tokio::io::split` so that `recv` and
//! `send` on the same socket can proceed concurrently (a parked `recv` does not
//! block a concurrent `send`).  `tokio::io::split` is used here rather than
//! `TcpStream::into_split` because a `TlsStream` is a single duplex object (the
//! rustls record state is shared); `tokio::io::split` wraps it in a `BiLock`
//! that lets the read and write halves interleave correctly over the one
//! underlying stream.
//!
//! ## Design note: ownership tracking (controlling_process/2)
//!
//! `ssl:controlling_process/2` transfers the TLS socket to a fresh connection
//! process; the new owner is the target of active-mode `{ssl, Socket, Data}` /
//! `{ssl_closed, Socket}` messages.  `TlsSocketState` records the owner pid;
//! see the matching note in `dreamvm-bif-inet::resource` for why recording the
//! owner here is the durable, layer-correct half of the transfer and why the
//! mailbox flush + active-delivery loop live above this crate in the layer DAG.
//!
//! Both types implement `dreamvm_resources::ResourceState` via the blanket
//! impl (`Send + Sync + 'static`).  They are wrapped in
//! `dreamvm_resources::Resource<T>` and type-erased to `ResourceRef` before
//! being returned to the Erlang term universe.
//!
//! ## Arc-clone pattern (chunk 2 + 3 shape)
//!
//! Mirrors the pattern used in `dreamvm-bif-inet::resource` after the
//! block_on elimination (chunk 1):
//!
//! - `tls_listener_close`: sync. The `TcpListener` is stored as
//!   `Option<Arc<TcpListener>>` behind a `std::sync::Mutex`. Close takes the
//!   `Option` synchronously; the fd closes when the last `Arc<TcpListener>`
//!   clone drops. `tls_listener_accept` clones the `Arc` under the brief std
//!   lock, drops the lock, then awaits `accept()` on the clone -- no std mutex
//!   held across any `.await`.
//!
//! - `tls_socket_close`: async (genuinely async -- `WriteHalf::shutdown().await`
//!   sends the TLS close_notify alert over the network). BIF body routes via
//!   `trap_io`; the owner-EOL sweep fires and forgets via `handle.spawn`.
//!   Mirrors OTP's `ssl:close/1` -> `ssl_gen_statem:close/2` which also drives
//!   async shutdown of the TLS connection.
//!
//! - `tls_socket_peercert`: sync. `peer_cert_der` is stored behind a
//!   `std::sync::Mutex` (it is written once at handshake time and then only
//!   read). The BIF body reads it synchronously inside `with_value` -- no
//!   tokio mutex, no block_on.
//!
//! - `spawn_tls_socket_reader`: holds the tokio read-half mutex only once at
//!   task start, takes the half out of the `Option`, then loops lock-free.
//!   No mutex held across any `.await` in the loop.
//!
//! ## OTP citations
//!
//! - `ssl:listen/2`:   `lib/ssl/src/ssl.erl:listen/2`
//! - `ssl:accept/1,2`: `lib/ssl/src/ssl.erl:accept/1,2` (also
//!   `transport_accept/1` + `handshake/1,2` in OTP >= 21)
//! - `ssl:send/2`:     `lib/ssl/src/ssl.erl:send/2`
//! - `ssl:recv/2,3`:   `lib/ssl/src/ssl.erl:recv/2,3`
//! - `ssl:close/1`:    `lib/ssl/src/ssl.erl:close/1`
//! - `ssl:peercert/1`: `lib/ssl/src/ssl.erl:peercert/1`

use std::net::SocketAddr;
use std::sync::Arc;

use dreamvm_term::Pid;
use tokio::io::{ReadHalf, WriteHalf};
use tokio::net::TcpListener;
use tokio::sync::Mutex as TokioMutex;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

// ---------------------------------------------------------------------------
// TlsListenerState
// ---------------------------------------------------------------------------

/// The live-listener cell: an `Arc<TcpListener>` behind a `std::sync::Mutex`
/// so that `tls_listener_close` can take it synchronously (no `.await`) while
/// `tls_listener_accept` can clone the inner `Arc` under a brief lock, drop the
/// lock, and then await `accept()` on the cloned reference.
///
/// Mirrors `dreamvm-bif-inet::resource::ListenerCell`.
pub(crate) type TlsListenerCell = Arc<std::sync::Mutex<Option<Arc<TcpListener>>>>;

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
    /// Local address the listener is bound to, captured at construction.
    local_addr: SocketAddr,
    /// The owning process pid -- the process that called `ssl:listen/2`.
    ///
    /// A listener is not handed off via `controlling_process/2`; its owner is
    /// fixed at creation. Recorded so the owner-EOL sweep
    /// (`close_owned_sockets_for_owner`) can release the listen fd if the
    /// listening process exits without `ssl:close/1`. `None` only for listeners
    /// created off a scheduler slot (unit tests), which the sweep never runs
    /// against.
    owner: Option<Pid>,
}

impl TlsListenerState {
    /// Wrap a `TcpListener` + `TlsAcceptor` in `TlsListenerState`, recording the
    /// owning pid.
    ///
    /// `owner` is the process that called `ssl:listen/2` (captured from the
    /// scheduler slot). `None` for off-slot construction (unit tests).
    pub fn new(listener: TcpListener, acceptor: TlsAcceptor, owner: Option<Pid>) -> Self {
        let local_addr = listener
            .local_addr()
            .expect("TcpListener::local_addr must succeed on a bound listener");
        Self {
            inner: Arc::new(std::sync::Mutex::new(Some(Arc::new(listener)))),
            acceptor,
            local_addr,
            owner,
        }
    }

    /// Return the local address (bound address) of this listener.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Return the owning process pid, if one was recorded at creation.
    pub(crate) fn owner(&self) -> Option<Pid> {
        self.owner.clone()
    }

    /// Clone the inner `TlsListenerCell` and the `TlsAcceptor` for driving
    /// accept or close outside a `Resource::with_value` closure boundary.
    pub(crate) fn clone_inner(&self) -> (TlsListenerCell, TlsAcceptor) {
        (Arc::clone(&self.inner), self.acceptor.clone())
    }
}

/// Accept a TCP connection and complete the TLS handshake.
///
/// Clones the inner `Arc<TcpListener>` and the `TlsAcceptor` under a brief
/// `std::sync::Mutex` lock, drops the lock, then awaits `accept()` on the
/// cloned reference. The std mutex is never held across an `.await`.
///
/// OTP: `ssl:transport_accept/1` + `ssl:handshake/1` --
/// `lib/ssl/src/ssl.erl:transport_accept/1` and
/// `lib/ssl/src/ssl.erl:handshake/1`.
pub async fn tls_listener_accept(
    cell: &TlsListenerCell,
    acceptor: &TlsAcceptor,
) -> Result<(TlsStream<tokio::net::TcpStream>, SocketAddr), std::io::Error> {
    // Briefly lock to clone the Arc<TcpListener>; drop the guard before any await.
    let listener_arc: Option<Arc<TcpListener>> =
        cell.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let listener = match listener_arc {
        Some(l) => l,
        None => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "listener is closed",
            ));
        }
    };

    // Await the TCP accept outside the lock.
    let (tcp_stream, peer_addr) = listener.accept().await?;
    tracing::trace!(
        target: "dreamvm_bif_ssl::tls_accept",
        peer = %peer_addr,
        "tls_accept_tcp_ok",
    );

    // Drive the TLS handshake outside the listener lock.
    let tls_result = acceptor.accept(tcp_stream).await;
    match &tls_result {
        Ok(_) => tracing::trace!(
            target: "dreamvm_bif_ssl::tls_accept",
            peer = %peer_addr,
            "tls_accept_tls_ok",
        ),
        Err(e) => tracing::trace!(
            target: "dreamvm_bif_ssl::tls_accept",
            peer = %peer_addr,
            kind = ?e.kind(),
            error = %e,
            "tls_accept_tls_err",
        ),
    }
    let tls_stream = tls_result?;
    Ok((tls_stream, peer_addr))
}

/// Close the listener synchronously via a cloned `TlsListenerCell`.
///
/// Takes the `Arc<TcpListener>` out of the cell; when the last `Arc` clone
/// releases, the OS listening fd is closed. This is synchronous (no `.await`).
///
/// OTP: `ssl:close/1` listener path -- `lib/ssl/src/ssl.erl:close/1`.
pub fn tls_listener_close(cell: &TlsListenerCell) {
    let _ = cell.lock().unwrap_or_else(|e| e.into_inner()).take();
}

// ---------------------------------------------------------------------------
// TlsSocketState
// ---------------------------------------------------------------------------

/// The read half of a split TLS stream.
type TlsReadHalf = ReadHalf<TlsStream<tokio::net::TcpStream>>;
/// The write half of a split TLS stream.
type TlsWriteHalf = WriteHalf<TlsStream<tokio::net::TcpStream>>;

/// Internal mutable state for a TLS socket.
///
/// The TLS stream is split into independent read/write halves so a parked
/// `recv` (read half) does not block a concurrent `send` (write half). Each
/// half is reached through its own `Arc<TokioMutex<...>>`; the two paths share
/// no lock. `peer_cert_der` lives in its own `Arc<std::sync::Mutex<...>>` so
/// it remains readable synchronously from inside a `Resource::with_value`
/// closure, matching the `peercert` BIF's sync access pattern.
#[derive(Clone)]
pub(crate) struct TlsSocketInner {
    pub(crate) read_half: Arc<TokioMutex<Option<TlsReadHalf>>>,
    pub(crate) write_half: Arc<TokioMutex<Option<TlsWriteHalf>>>,
    /// DER-encoded peer certificate, captured after handshake (if present).
    /// Uses `std::sync::Mutex` (not tokio's) so `tls_socket_peercert` can read
    /// it synchronously without block_on or trap_io.
    pub(crate) peer_cert_der: Arc<std::sync::Mutex<Option<Vec<u8>>>>,
    /// Signals the active-mode reader to stop, so a `close/1` issued while the
    /// reader is parked in `read().await` does not deadlock on the read-half
    /// lock. See the matching field on `dreamvm_bif_inet`'s `SocketInner`.
    pub(crate) shutdown: Arc<tokio::sync::Notify>,
}

/// Resource state for a connected TLS socket.
///
/// OTP: `ssl:send/2`, `ssl:recv/2,3`, `ssl:close/1` --
/// `lib/ssl/src/ssl.erl`.
pub struct TlsSocketState {
    /// Shared, async-lockable socket halves. Cheap to clone (clones the inner
    /// `Arc`s); each half is reached and locked independently.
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
    /// The controlling process pid (target of active-mode `{ssl, _, _}`
    /// messages). `None` until assigned; `controlling_process/2` sets it.
    /// A `std::sync::Mutex` so it is readable/writable synchronously from
    /// inside a `Resource::with_value` closure.
    owner: std::sync::Mutex<Option<Pid>>,
    /// Active-mode delivery registration id in
    /// `dreamvm_resources::socket_delivery`, once a reader task is armed. See
    /// the matching field on `dreamvm_bif_inet`'s `SocketState`.
    delivery_id: std::sync::Mutex<Option<u64>>,
}

impl TlsSocketState {
    /// Wrap a `TlsStream` in `TlsSocketState`, splitting it into read/write
    /// halves.
    ///
    /// `peer_cert_der` is the DER-encoded peer certificate extracted from the
    /// handshake state, if the client presented one.
    ///
    /// `owner` is the process that created the socket (the accepting/connecting
    /// process), captured from the scheduler slot at BIF entry. It seeds the
    /// owner for the owner-EOL sweep; `controlling_process/2` re-targets it
    /// later. `None` for off-slot construction (unit tests).
    pub fn new(
        stream: TlsStream<tokio::net::TcpStream>,
        peer_addr: SocketAddr,
        peer_cert_der: Option<Vec<u8>>,
        owner: Option<Pid>,
    ) -> Self {
        let local_addr = stream
            .get_ref()
            .0
            .local_addr()
            .expect("TcpStream::local_addr must succeed on a connected socket");
        // Capture the ALPN-negotiated protocol bytes from the rustls
        // handshake state before splitting the stream (split halves do
        // not expose the rustls connection metadata).
        let alpn_protocol = stream
            .get_ref()
            .1
            .alpn_protocol()
            .map(|bytes| bytes.to_vec());
        let (read_half, write_half) = tokio::io::split(stream);
        Self {
            inner: TlsSocketInner {
                read_half: Arc::new(TokioMutex::new(Some(read_half))),
                write_half: Arc::new(TokioMutex::new(Some(write_half))),
                peer_cert_der: Arc::new(std::sync::Mutex::new(peer_cert_der)),
                shutdown: Arc::new(tokio::sync::Notify::new()),
            },
            peer_addr,
            local_addr,
            alpn_protocol,
            owner: std::sync::Mutex::new(owner),
            delivery_id: std::sync::Mutex::new(None),
        }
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
}

/// Spawn a tokio reader task pumping the TLS socket's read half into the
/// active-mode delivery channel.
///
/// ## No mutex held across `.await`
///
/// The read half lives behind `Arc<TokioMutex<Option<TlsReadHalf>>>`. At task
/// start the task acquires the tokio lock *once*, takes the read half out of
/// the `Option`, and then releases the lock. From that point on the task owns
/// the half directly and loops with `tokio::select!` over
/// `shutdown.notified()` vs `read_half.read()` -- no mutex is held across any
/// `.await` in the loop. Mirrors `dreamvm-bif-inet::spawn_socket_reader`'s
/// option (b).
///
/// OTP analogue: the ssl connection process's active-mode delivery of
/// `{ssl, S, Data}` / `{ssl_closed, S}` (`lib/ssl/src/ssl_gen_statem.erl`).
pub fn spawn_tls_socket_reader(
    inner: TlsSocketInner,
    tx: std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
    handle: &tokio::runtime::Handle,
) {
    use dreamvm_resources::socket_delivery::SocketMessage;
    use tokio::io::AsyncReadExt;

    let shutdown = Arc::clone(&inner.shutdown);
    handle.spawn(async move {
        // Take the read half out of the Option under a single lock acquisition.
        // After this the mutex is released and the loop runs lock-free.
        let mut read_half: TlsReadHalf = {
            let mut guard = inner.read_half.lock().await;
            match guard.take() {
                Some(rh) => rh,
                None => return, // read half already taken (socket closed before reader started)
            }
        };

        let mut buf = vec![0u8; 4096];
        loop {
            // Race one read against the shutdown notify. Neither branch holds
            // a mutex: the read half is owned directly by this task.
            let read_result = tokio::select! {
                biased;
                _ = shutdown.notified() => break,
                r = read_half.read(&mut buf) => r,
            };
            match read_result {
                Ok(0) => {
                    let _ = tx.send(SocketMessage::Closed);
                    break;
                }
                Ok(n) => {
                    if tx.send(SocketMessage::Data(buf[..n].to_vec())).is_err() {
                        break;
                    }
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
    let mut wh = inner.write_half.lock().await;
    match &mut *wh {
        Some(s) => s.write_all(&data).await,
        None => Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "socket is closed",
        )),
    }
}

/// Receive bytes via a cloned `TlsSocketInner` arc.
///
/// - `length == 0`: block until some data arrives, then return all data the
///   TLS stream has already decrypted into its internal buffer (draining
///   across TLS-record boundaries).
/// - `length > 0`: read exactly `length` bytes.
///
/// For `length == 0`, OTP's `ssl_gen_statem:recv` returns all buffered data,
/// accumulating across multiple TLS records. A single `read()` can return only
/// the first decrypted record's bytes when data spans several records, leaving
/// the rest in the rustls plaintext buffer; the drain loop below collects them
/// without blocking on new network bytes.
///
/// OTP: `ssl:recv/2,3` -- `lib/ssl/src/ssl.erl:recv/2,3`.
pub async fn tls_socket_recv(
    inner: &TlsSocketInner,
    length: usize,
) -> Result<Vec<u8>, std::io::Error> {
    use tokio::io::AsyncReadExt;
    let mut rh = inner.read_half.lock().await;
    match &mut *rh {
        Some(s) => {
            if length == 0 {
                // First read blocks until at least one byte (or EOF) arrives.
                let mut out = vec![0u8; 4096];
                let n = s.read(&mut out).await?;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "connection closed",
                    ));
                }
                out.truncate(n);

                // Drain any further bytes the TLS stream has already decrypted
                // into its plaintext buffer. A zero-duration timeout polls the
                // read once: ready bytes are appended, a pending read (no more
                // buffered data) ends the drain without waiting on the network.
                let mut chunk = vec![0u8; 4096];
                loop {
                    match tokio::time::timeout(std::time::Duration::ZERO, s.read(&mut chunk)).await
                    {
                        Ok(Ok(0)) => break, // EOF -- nothing more buffered.
                        Ok(Ok(m)) => out.extend_from_slice(&chunk[..m]),
                        Ok(Err(e)) => return Err(e), // Real read error.
                        Err(_elapsed) => break,      // No more immediately-ready bytes.
                    }
                }
                Ok(out)
            } else {
                let mut buf = vec![0u8; length];
                s.read_exact(&mut buf).await?;
                Ok(buf)
            }
        }
        None => Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "socket is closed",
        )),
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
    // Signal the active-mode reader to stop before contending for the read-half
    // lock (see `dreamvm_bif_inet::resource::socket_close`). `notify_one`
    // latches so the signal is not lost to a race.
    inner.shutdown.notify_one();
    // Shut down the write half to emit close_notify, then take both halves so
    // the underlying stream drops (closing the TCP fd). This is the
    // deterministic drop-hook path; an implicit drop of the last `Arc` clone of
    // either half achieves the fd close on its own.
    if let Some(mut s) = inner.write_half.lock().await.take() {
        // Best-effort shutdown; ignore errors (socket may already be gone).
        let _ = s.shutdown().await;
    }
    let _ = inner.read_half.lock().await.take();
}

/// Retrieve the DER-encoded peer certificate synchronously.
///
/// `peer_cert_der` is stored behind a `std::sync::Mutex` (written once at
/// handshake time, never mutated again), so this is a sync lock + clone with no
/// `.await` or `block_on`.
///
/// OTP: `ssl:peercert/1` -- `lib/ssl/src/ssl.erl:peercert/1`.
pub fn tls_socket_peercert(inner: &TlsSocketInner) -> Option<Vec<u8>> {
    inner
        .peer_cert_der
        .lock()
        .expect("peercert mutex poisoned")
        .clone()
}
