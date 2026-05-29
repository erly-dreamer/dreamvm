//! Resource types for TLS listener and socket handles.
//!
//! `TlsListenerState` wraps a `tokio::net::TcpListener` plus a
//! `tokio_rustls::TlsAcceptor` (which owns the `rustls::ServerConfig`).
//! It is stored in a `Repr::Resource` term handed back to Erlang code as the
//! opaque TLS listener handle.
//!
//! `TlsSocketState` wraps a `tokio_rustls::server::TlsStream<TcpStream>` --
//! the connected, post-handshake TLS socket.  The stream is stored behind a
//! `tokio::sync::Mutex` so that `recv` and `send` operations on the same socket
//! from different BIF call sites are serialised correctly.
//!
//! Both types implement `dreamvm_resources::ResourceState` via the blanket
//! impl (`Send + Sync + 'static`).  They are wrapped in
//! `dreamvm_resources::Resource<T>` and type-erased to `ResourceRef` before
//! being returned to the Erlang term universe.
//!
//! ## Arc-clone pattern
//!
//! Mirrors the pattern used in `dreamvm-bif-inet::resource`: each resource type
//! stores mutable state in a `std::sync::Arc<tokio::sync::Mutex<...>>` and
//! exposes a sync `clone_inner` method. BIF callers clone the `Arc` from within
//! `Resource::with_value`, then drive async I/O via `block_on` outside the
//! closure boundary.
//!
//! ## OTP citations
//!
//! - `ssl:listen/2`:   `lib/ssl/src/ssl.erl:listen/2`
//! - `ssl:accept/1,2`: `lib/ssl/src/ssl.erl:accept/1,2` (also
//!   `transport_accept/1` + `handshake/1,2` in OTP >= 21)
//! - `ssl:send/2`:     `lib/ssl/src/ssl.erl:send/2`
//! - `ssl:recv/2,3`:   `lib/ssl/src/ssl.erl:recv/2,3`
//! - `ssl:close/1`:    `lib/ssl/src/ssl.erl:close/1`

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

// ---------------------------------------------------------------------------
// TlsListenerState
// ---------------------------------------------------------------------------

/// Internal mutable state for a TLS listener.
pub(crate) struct TlsListenerInner {
    pub(crate) listener: Option<TcpListener>,
    pub(crate) acceptor: TlsAcceptor,
}

/// Resource state for a bound-and-listening TLS socket.
///
/// Wraps a TCP listener together with a `TlsAcceptor` that carries the
/// `rustls::ServerConfig` (certificate + private key).  After a TCP accept
/// the acceptor drives the TLS handshake.
///
/// OTP: `ssl:listen/2` -- `lib/ssl/src/ssl.erl:listen/2`.
pub struct TlsListenerState {
    /// Shared, async-lockable listener state.
    inner: Arc<Mutex<TlsListenerInner>>,
    /// Local address the listener is bound to, captured at construction.
    local_addr: SocketAddr,
}

impl TlsListenerState {
    /// Wrap a `TcpListener` + `TlsAcceptor` in `TlsListenerState`.
    pub fn new(listener: TcpListener, acceptor: TlsAcceptor) -> Self {
        let local_addr = listener
            .local_addr()
            .expect("TcpListener::local_addr must succeed on a bound listener");
        Self {
            inner: Arc::new(Mutex::new(TlsListenerInner {
                listener: Some(listener),
                acceptor,
            })),
            local_addr,
        }
    }

    /// Return the local address (bound address) of this listener.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Clone the inner `Arc` for async driving outside a `with_value` closure.
    pub(crate) fn clone_inner(&self) -> Arc<Mutex<TlsListenerInner>> {
        Arc::clone(&self.inner)
    }
}

/// Accept a TCP connection and complete the TLS handshake.
///
/// Returns the resulting `TlsStream` on success.
///
/// OTP: `ssl:transport_accept/1` + `ssl:handshake/1` --
/// `lib/ssl/src/ssl.erl:transport_accept/1` and
/// `lib/ssl/src/ssl.erl:handshake/1`.
pub async fn tls_listener_accept(
    inner: &Arc<Mutex<TlsListenerInner>>,
) -> Result<(TlsStream<tokio::net::TcpStream>, SocketAddr), std::io::Error> {
    // Lock briefly to accept the TCP connection, then release before handshake.
    let (tcp_stream, peer_addr) = {
        let guard = inner.lock().await;
        match &guard.listener {
            Some(l) => l.accept().await?,
            None => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "listener is closed",
                ));
            }
        }
    };

    // Drive the TLS handshake outside the listener lock so concurrent accepts
    // are not serialised by handshake latency (unlikely at v0.4 single-thread
    // but correct either way).
    let acceptor = {
        let guard = inner.lock().await;
        guard.acceptor.clone()
    };
    let tls_stream = acceptor.accept(tcp_stream).await?;
    Ok((tls_stream, peer_addr))
}

/// Close the listener.
pub async fn tls_listener_close(inner: &Arc<Mutex<TlsListenerInner>>) {
    let mut guard = inner.lock().await;
    let _ = guard.listener.take();
}

// ---------------------------------------------------------------------------
// TlsSocketState
// ---------------------------------------------------------------------------

/// Internal mutable state for a TLS socket.
pub(crate) struct TlsSocketInner {
    pub(crate) stream: Option<TlsStream<tokio::net::TcpStream>>,
    /// DER-encoded peer certificate, captured after handshake (if present).
    pub(crate) peer_cert_der: Option<Vec<u8>>,
}

/// Resource state for a connected TLS socket.
///
/// The inner `TlsStream` is wrapped in an `Arc<Mutex<...>>` for the same
/// reason as `TlsListenerState`.
///
/// OTP: `ssl:send/2`, `ssl:recv/2,3`, `ssl:close/1` --
/// `lib/ssl/src/ssl.erl`.
pub struct TlsSocketState {
    /// Shared, async-lockable socket state.
    inner: Arc<Mutex<TlsSocketInner>>,
    /// Remote address, captured at construction.
    peer_addr: SocketAddr,
    /// Local address, captured at construction.
    local_addr: SocketAddr,
}

impl TlsSocketState {
    /// Wrap a `TlsStream` in `TlsSocketState`.
    ///
    /// `peer_cert_der` is the DER-encoded peer certificate extracted from the
    /// handshake state, if the client presented one.
    pub fn new(
        stream: TlsStream<tokio::net::TcpStream>,
        peer_addr: SocketAddr,
        peer_cert_der: Option<Vec<u8>>,
    ) -> Self {
        let local_addr = stream
            .get_ref()
            .0
            .local_addr()
            .expect("TcpStream::local_addr must succeed on a connected socket");
        Self {
            inner: Arc::new(Mutex::new(TlsSocketInner {
                stream: Some(stream),
                peer_cert_der,
            })),
            peer_addr,
            local_addr,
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

    /// Clone the inner `Arc` for async driving outside a `with_value` closure.
    pub(crate) fn clone_inner(&self) -> Arc<Mutex<TlsSocketInner>> {
        Arc::clone(&self.inner)
    }
}

/// Send bytes via a cloned `TlsSocketInner` arc.
///
/// OTP: `ssl:send/2` -- `lib/ssl/src/ssl.erl:send/2`.
pub async fn tls_socket_send(
    inner: &Arc<Mutex<TlsSocketInner>>,
    data: Vec<u8>,
) -> Result<(), std::io::Error> {
    use tokio::io::AsyncWriteExt;
    let mut guard = inner.lock().await;
    match &mut guard.stream {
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
    inner: &Arc<Mutex<TlsSocketInner>>,
    length: usize,
) -> Result<Vec<u8>, std::io::Error> {
    use tokio::io::AsyncReadExt;
    let mut guard = inner.lock().await;
    match &mut guard.stream {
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
/// Sends a TLS close_notify alert before dropping the stream, matching OTP
/// `ssl:close/1` semantics.
///
/// OTP: `ssl:close/1` -- `lib/ssl/src/ssl.erl:close/1`.
pub async fn tls_socket_close(inner: &Arc<Mutex<TlsSocketInner>>) {
    use tokio::io::AsyncWriteExt;
    let mut guard = inner.lock().await;
    if let Some(mut s) = guard.stream.take() {
        // Best-effort shutdown; ignore errors (socket may already be gone).
        let _ = s.shutdown().await;
    }
}

/// Retrieve the DER-encoded peer certificate, if one was presented.
///
/// OTP: `ssl:peercert/1` -- `lib/ssl/src/ssl.erl:peercert/1`.
pub async fn tls_socket_peercert(inner: &Arc<Mutex<TlsSocketInner>>) -> Option<Vec<u8>> {
    let guard = inner.lock().await;
    guard.peer_cert_der.clone()
}
