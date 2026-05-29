//! Resource types for TCP listener and socket handles.
//!
//! `ListenerState` wraps a `tokio::net::TcpListener` and is stored in a
//! `Repr::Resource` term handed back to Erlang code as the opaque listener
//! handle.
//!
//! `SocketState` wraps a `tokio::net::TcpStream` (TCP connection). The stream
//! is stored behind a `tokio::sync::Mutex` so that `recv` and `send`
//! operations on the same socket from different BIF call sites are
//! serialised correctly.
//!
//! Both types implement `dreamvm_resources::ResourceState` via the blanket
//! impl (`Send + Sync + 'static`). They are wrapped in
//! `dreamvm_resources::Resource<T>` and type-erased to `ResourceRef` before
//! being returned to the Erlang term universe.
//!
//! ## Design note: Arc-clone pattern for async access
//!
//! `Resource<T>::with_value` gives a `&T` via a closure. Async methods on `T`
//! that take `&self` produce futures that borrow `T` -- those borrows cannot
//! escape the `with_value` closure boundary. To bridge this, each resource type
//! stores the mutable state in a `std::sync::Arc<tokio::sync::Mutex<...>>` and
//! exposes a sync `clone_inner` method that clones the `Arc`. BIF callers clone
//! the `Arc` from within `with_value`, then drive the async operation with
//! `block_on` outside the closure.
//!
//! ## OTP citations
//!
//! - `gen_tcp` socket lifecycle: `lib/kernel/src/gen_tcp.erl`
//! - Socket resource type: `erts/emulator/nifs/common/socket_nif.c`
//!   `ESock_NativeSocketData` (the NIF resource wrapping the OS fd).

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::Mutex;

// ---------------------------------------------------------------------------
// ListenerState
// ---------------------------------------------------------------------------

/// Internal mutable state for a TCP listener.
pub(crate) struct ListenerInner {
    listener: Option<TcpListener>,
}

/// Resource state for a bound-and-listening TCP socket.
///
/// The inner `TcpListener` is wrapped in an `Arc<Mutex<...>>` so that BIF
/// callers can clone the `Arc` within `Resource::with_value` and then drive
/// async operations outside the closure boundary.
///
/// Closing a `ListenerState` resource drops the `TcpListener`, which closes
/// the OS file descriptor.
///
/// OTP: `gen_tcp:listen/2` returns an opaque socket handle.
/// `lib/kernel/src/gen_tcp.erl:listen/2`
pub struct ListenerState {
    /// Shared, async-lockable listener state.
    inner: Arc<Mutex<ListenerInner>>,
    /// The local address the listener is bound to, captured at construction.
    local_addr: SocketAddr,
}

impl ListenerState {
    /// Wrap a `TcpListener` in `ListenerState`.
    pub fn new(listener: TcpListener) -> Self {
        let local_addr = listener
            .local_addr()
            .expect("TcpListener::local_addr must succeed on a bound listener");
        Self {
            inner: Arc::new(Mutex::new(ListenerInner {
                listener: Some(listener),
            })),
            local_addr,
        }
    }

    /// Return the local address (bound address) of this listener.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Clone the inner `Arc` so the caller can drive async operations outside
    /// a `Resource::with_value` closure boundary.
    pub(crate) fn clone_inner(&self) -> Arc<Mutex<ListenerInner>> {
        Arc::clone(&self.inner)
    }
}

/// Drive an accept on a cloned `ListenerInner` arc.
///
/// Called by BIF code after cloning the arc from within `with_value`.
pub async fn listener_accept(
    inner: &Arc<Mutex<ListenerInner>>,
) -> Result<(tokio::net::TcpStream, SocketAddr), std::io::Error> {
    let guard = inner.lock().await;
    match &guard.listener {
        Some(l) => l.accept().await,
        None => Err(std::io::Error::new(
            std::io::ErrorKind::NotConnected,
            "listener is closed",
        )),
    }
}

/// Close a listener via a cloned `ListenerInner` arc.
pub async fn listener_close(inner: &Arc<Mutex<ListenerInner>>) {
    let mut guard = inner.lock().await;
    let _ = guard.listener.take();
}

// ---------------------------------------------------------------------------
// SocketState
// ---------------------------------------------------------------------------

/// Internal mutable state for a TCP socket.
pub(crate) struct SocketInner {
    pub(crate) stream: Option<tokio::net::TcpStream>,
}

/// Resource state for a connected TCP socket.
///
/// The inner `TcpStream` is wrapped in an `Arc<Mutex<...>>` for the same
/// reason as `ListenerState`: BIF callers clone the `Arc` to bridge the
/// `with_value` closure boundary.
///
/// OTP: `gen_tcp:connect/3` and `gen_tcp:accept/1` both return an opaque
/// socket handle. `lib/kernel/src/gen_tcp.erl`.
pub struct SocketState {
    /// Shared, async-lockable socket state.
    inner: Arc<Mutex<SocketInner>>,
}

impl SocketState {
    /// Wrap a `TcpStream` in `SocketState`.
    pub fn new(stream: tokio::net::TcpStream) -> Self {
        Self {
            inner: Arc::new(Mutex::new(SocketInner {
                stream: Some(stream),
            })),
        }
    }

    /// Clone the inner `Arc` so the caller can drive async operations outside
    /// a `Resource::with_value` closure boundary.
    pub(crate) fn clone_inner(&self) -> Arc<Mutex<SocketInner>> {
        Arc::clone(&self.inner)
    }
}

/// Read the remote peer address live from the kernel via a cloned arc.
///
/// OTP's `inet:peername/1` makes a `getpeername` syscall on each call rather
/// than returning a value cached at construction; this mirrors that by
/// querying the live `TcpStream::peer_addr()`. Returns `None` if the socket is
/// closed.
///
/// OTP: `lib/kernel/src/inet.erl` `peername/1` -> `prim_inet:peername`.
pub async fn socket_peer_addr(inner: &Arc<Mutex<SocketInner>>) -> Option<SocketAddr> {
    let guard = inner.lock().await;
    guard.stream.as_ref().and_then(|s| s.peer_addr().ok())
}

/// Read the local address live from the kernel via a cloned arc.
///
/// OTP's `inet:sockname/1` makes a `getsockname` syscall on each call; this
/// mirrors that via the live `TcpStream::local_addr()`. Returns `None` if the
/// socket is closed.
///
/// OTP: `lib/kernel/src/inet.erl` `sockname/1` -> `prim_inet:sockname`.
pub async fn socket_local_addr(inner: &Arc<Mutex<SocketInner>>) -> Option<SocketAddr> {
    let guard = inner.lock().await;
    guard.stream.as_ref().and_then(|s| s.local_addr().ok())
}

/// Send bytes via a cloned `SocketInner` arc.
///
/// OTP: `gen_tcp:send/2` -- `lib/kernel/src/gen_tcp.erl:send/2`.
pub async fn socket_send(
    inner: &Arc<Mutex<SocketInner>>,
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
/// - `length > 0`: read exactly `length` bytes.
///
/// OTP: `gen_tcp:recv/2,3` -- `lib/kernel/src/gen_tcp.erl:recv/2`.
pub async fn socket_recv(
    inner: &Arc<Mutex<SocketInner>>,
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

                // Drain any further bytes already sitting in the socket buffer.
                // A zero-duration timeout polls the read once: ready bytes are
                // appended, a pending read (nothing more buffered) ends the
                // drain without waiting on the network.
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

/// Close a socket via a cloned `SocketInner` arc.
pub async fn socket_close(inner: &Arc<Mutex<SocketInner>>) {
    let mut guard = inner.lock().await;
    let _ = guard.stream.take();
}
