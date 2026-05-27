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
    /// Remote address, captured at construction.
    peer_addr: SocketAddr,
    /// Local address, captured at construction.
    local_addr: SocketAddr,
}

impl SocketState {
    /// Wrap a `TcpStream` in `SocketState`.
    pub fn new(stream: tokio::net::TcpStream) -> Self {
        let peer_addr = stream
            .peer_addr()
            .expect("TcpStream::peer_addr must succeed on a connected socket");
        let local_addr = stream
            .local_addr()
            .expect("TcpStream::local_addr must succeed on a connected socket");
        Self {
            inner: Arc::new(Mutex::new(SocketInner {
                stream: Some(stream),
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

    /// Clone the inner `Arc` so the caller can drive async operations outside
    /// a `Resource::with_value` closure boundary.
    pub(crate) fn clone_inner(&self) -> Arc<Mutex<SocketInner>> {
        Arc::clone(&self.inner)
    }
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
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await?;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "connection closed",
                    ));
                }
                buf.truncate(n);
                Ok(buf)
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
