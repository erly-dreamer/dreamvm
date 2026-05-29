//! Resource types for TCP listener and socket handles.
//!
//! `ListenerState` wraps a `tokio::net::TcpListener` and is stored in a
//! `Repr::Resource` term handed back to Erlang code as the opaque listener
//! handle.
//!
//! `SocketState` wraps a connected `tokio::net::TcpStream`, split into
//! independent read and write halves (`OwnedReadHalf` / `OwnedWriteHalf`) so
//! that `recv` and `send` on the same socket can proceed concurrently.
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
//! ## Design note: read/write split (A6 v0.5 follow-up)
//!
//! A connection process (Bandit/Phoenix per-connection worker, a WebSocket
//! handler) reads and writes the same socket concurrently. At v0.4 a single
//! `Mutex<SocketInner>` serialised send and recv: a blocking `recv` held the
//! lock and stalled any concurrent `send`. The fix is `TcpStream::into_split`,
//! which yields an `OwnedReadHalf` and an `OwnedWriteHalf` over the same fd.
//! Each half lives behind its own `Mutex`, so `socket_recv` locks only the read
//! half and `socket_send` locks only the write half -- the two paths never
//! contend. This does not change the v0.4 `block_on` stance (full trap-resume
//! is a separate chunk); it only removes the artificial cross-direction
//! serialisation.
//!
//! ## Design note: ownership tracking (controlling_process/2)
//!
//! `gen_tcp:controlling_process/2` transfers the socket from the accepting
//! process to a fresh connection worker. The new owner is the pid that future
//! active-mode `{tcp, Socket, Data}` / `{tcp_closed, Socket}` messages must be
//! delivered to. `SocketState` records the owner pid (`owner`); a successful
//! `controlling_process/2` updates it. The owner is consulted by the active-mode
//! delivery loop once the scheduler/process model wires socket-message delivery
//! (the cross-crate integration tracked separately from A6). Recording it here
//! is the durable, layer-correct half of the transfer: the socket carries its
//! controlling pid regardless of which scheduler chunk lands the delivery loop.
//!
//! ## Design note: drop hook (A6 v0.5 follow-up)
//!
//! Closing a socket is driven by dropping its owned halves: when the last
//! `Arc` clone of an `OwnedReadHalf` / `OwnedWriteHalf` drops, the OS fd closes.
//! `gen_tcp:close/1` takes the halves explicitly (`socket_close`) for a
//! deterministic close; a process that exits without calling `close/1` still
//! releases the fd once the last clone drops. `ListenerInner` carries an
//! explicit `Drop` to make the listener-fd close deterministic at the drop
//! point. Note: while the thread-local `SOCKET_TABLE` / `LISTENER_TABLE` holds a
//! clone (until `gen_tcp:close/1` removes it), the last clone does not drop on
//! its own -- that table-pinning limitation is the separate `ResourceTable`
//! v0.5 item, not the drop hook itself.
//!
//! ## OTP citations
//!
//! - `gen_tcp` socket lifecycle: `lib/kernel/src/gen_tcp.erl`
//! - `gen_tcp:controlling_process/2`: `lib/kernel/src/inet.erl:4584`
//!   (`tcp_controlling_process/2`).
//! - Socket resource type: `erts/emulator/nifs/common/socket_nif.c`
//!   `ESock_NativeSocketData` (the NIF resource wrapping the OS fd).

use std::net::SocketAddr;
use std::sync::Arc;

use dreamvm_term::Pid;
use tokio::net::TcpListener;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::Mutex;

// ---------------------------------------------------------------------------
// ListenerState
// ---------------------------------------------------------------------------

/// Internal mutable state for a TCP listener.
pub(crate) struct ListenerInner {
    listener: Option<TcpListener>,
}

impl Drop for ListenerInner {
    fn drop(&mut self) {
        // Dropping the `TcpListener` closes the listening fd. The explicit take
        // makes the close deterministic at the drop point (drop hook).
        let _ = self.listener.take();
    }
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
    /// The owning process pid -- the process that called `gen_tcp:listen/2`.
    ///
    /// Unlike a connection socket, a listener is not handed off via
    /// `controlling_process/2`; its owner is fixed at creation. Recorded so the
    /// owner-EOL sweep (`close_owned_sockets_for_owner`) can release the listen
    /// fd if the listening process exits without `gen_tcp:close/1`. `None` only
    /// for listeners created off a scheduler slot (unit tests), which the sweep
    /// never runs against.
    owner: Option<Pid>,
}

impl ListenerState {
    /// Wrap a `TcpListener` in `ListenerState`, recording the owning pid.
    ///
    /// `owner` is the process that called `gen_tcp:listen/2` (captured from the
    /// scheduler slot via `async_bif::current_pid()`). `None` for off-slot
    /// construction (unit tests).
    pub fn new(listener: TcpListener, owner: Option<Pid>) -> Self {
        let local_addr = listener
            .local_addr()
            .expect("TcpListener::local_addr must succeed on a bound listener");
        Self {
            inner: Arc::new(Mutex::new(ListenerInner {
                listener: Some(listener),
            })),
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

/// Internal mutable state for a connected TCP socket.
///
/// The stream is split into an independent read half and write half so that a
/// `recv` in flight does not block a concurrent `send` (and vice versa). Each
/// half lives behind its own `Mutex` and is reached through its own `Arc`, so
/// the read and write paths share no lock: a blocking `recv` holds only the
/// read-half mutex, leaving the write-half mutex free for a concurrent `send`.
#[derive(Clone)]
pub(crate) struct SocketInner {
    pub(crate) read_half: Arc<Mutex<Option<OwnedReadHalf>>>,
    pub(crate) write_half: Arc<Mutex<Option<OwnedWriteHalf>>>,
    /// Signals the active-mode reader task to stop. Notified by `socket_close`
    /// so a `close/1` issued while the reader is parked in `read().await` (no
    /// inbound data, no EOF) does not deadlock: the reader races its read
    /// against this notify in a `select!` and, on notification, drops the read
    /// future (releasing the read-half lock) before close takes the half.
    pub(crate) shutdown: Arc<tokio::sync::Notify>,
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
    /// Shared, async-lockable socket halves. Cheap to clone (clones the two
    /// inner `Arc`s); each half is reached and locked independently.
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
}

impl SocketState {
    /// Wrap a `TcpStream` in `SocketState`, splitting it into read/write halves
    /// and recording the initial owning pid.
    ///
    /// `owner` is the process that created the socket (the `accept`ing or
    /// `connect`ing process), captured from the scheduler slot at BIF entry. It
    /// seeds the owner so the owner-EOL sweep can release the fd if that process
    /// exits before any `controlling_process/2` handoff. `controlling_process/2`
    /// later re-targets it via [`set_owner`][Self::set_owner]. `None` for
    /// off-slot construction (unit tests), which the sweep never runs against.
    pub fn new(stream: tokio::net::TcpStream, owner: Option<Pid>) -> Self {
        let (read_half, write_half) = stream.into_split();
        Self {
            inner: SocketInner {
                read_half: Arc::new(Mutex::new(Some(read_half))),
                write_half: Arc::new(Mutex::new(Some(write_half))),
                shutdown: Arc::new(tokio::sync::Notify::new()),
            },
            owner: std::sync::Mutex::new(owner),
            delivery_id: std::sync::Mutex::new(None),
        }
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
}

/// Spawn a tokio reader task that pumps the socket's read half into the
/// active-mode delivery channel.
///
/// The task loops reading the read half; each successful read produces a
/// [`SocketMessage::Data`], EOF produces [`SocketMessage::Closed`], and a read
/// error produces [`SocketMessage::Error`]. It exits when the peer closes, on a
/// read error, or when the channel receiver is dropped (socket deregistered).
///
/// Using the read half (not a full duplex lock) means a concurrent `send` on the
/// write half is never blocked by this reader (A6's split). The reader only ever
/// holds the read-half mutex.
///
/// OTP analogue: the inet driver's `tcp_inet_input` read callback that, in
/// active mode, posts `{tcp, S, Data}` / `{tcp_closed, S}` to the owner
/// (`erts/emulator/drivers/common/inet_drv.c`).
pub fn spawn_socket_reader(
    inner: SocketInner,
    tx: std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
    handle: &tokio::runtime::Handle,
) {
    use dreamvm_resources::socket_delivery::SocketMessage;
    use tokio::io::AsyncReadExt;

    let shutdown = Arc::clone(&inner.shutdown);
    handle.spawn(async move {
        let mut buf = vec![0u8; 4096];
        loop {
            // Race one read against the shutdown notify. On a read win we hold
            // the read-half lock only for that read; on a shutdown win the read
            // future is dropped (releasing the lock) so a concurrent `close/1`
            // can take the read half without deadlocking.
            let read_result = {
                let mut rh = inner.read_half.lock().await;
                let Some(s) = rh.as_mut() else {
                    break; // read half taken (socket closed): stop.
                };
                tokio::select! {
                    biased;
                    _ = shutdown.notified() => break,
                    r = s.read(&mut buf) => r,
                }
            };
            match read_result {
                Ok(0) => {
                    let _ = tx.send(SocketMessage::Closed);
                    break;
                }
                Ok(n) => {
                    if tx.send(SocketMessage::Data(buf[..n].to_vec())).is_err() {
                        break; // receiver dropped: socket deregistered.
                    }
                }
                Err(e) => {
                    let reason = io_error_reason(&e);
                    let _ = tx.send(SocketMessage::Error(reason));
                    break;
                }
            }
        }
    });
}

/// Map a read-side `std::io::Error` to an OTP POSIX reason atom name for the
/// `{tcp_error, S, Reason}` / `{ssl_error, S, Reason}` message.
fn io_error_reason(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::ConnectionReset => "econnreset",
        std::io::ErrorKind::ConnectionAborted => "econnaborted",
        std::io::ErrorKind::TimedOut => "etimedout",
        std::io::ErrorKind::NotConnected | std::io::ErrorKind::UnexpectedEof => "closed",
        _ => "closed",
    }
    .to_string()
}

/// Read the remote peer address live from the kernel via a cloned arc.
///
/// OTP's `inet:peername/1` makes a `getpeername` syscall on each call rather
/// than returning a value cached at construction; this mirrors that by
/// querying the live read half's `peer_addr()`. Returns `None` if the socket is
/// closed.
///
/// OTP: `lib/kernel/src/inet.erl` `peername/1` -> `prim_inet:peername`.
pub async fn socket_peer_addr(inner: &SocketInner) -> Option<SocketAddr> {
    let rh = inner.read_half.lock().await;
    rh.as_ref().and_then(|s| s.peer_addr().ok())
}

/// Read the local address live from the kernel via a cloned arc.
///
/// OTP's `inet:sockname/1` makes a `getsockname` syscall on each call; this
/// mirrors that via the live read half's `local_addr()`. Returns `None` if the
/// socket is closed.
///
/// OTP: `lib/kernel/src/inet.erl` `sockname/1` -> `prim_inet:sockname`.
pub async fn socket_local_addr(inner: &SocketInner) -> Option<SocketAddr> {
    let rh = inner.read_half.lock().await;
    rh.as_ref().and_then(|s| s.local_addr().ok())
}

/// Send bytes via a cloned `SocketInner` arc.
///
/// Locks only the write half, so a concurrent `socket_recv` (which locks the
/// read half) is not blocked.
///
/// OTP: `gen_tcp:send/2` -- `lib/kernel/src/gen_tcp.erl:send/2`.
pub async fn socket_send(inner: &SocketInner, data: Vec<u8>) -> Result<(), std::io::Error> {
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
/// Locks only the read half, so a concurrent `socket_send` is not blocked.
///
/// OTP: `gen_tcp:recv/2,3` -- `lib/kernel/src/gen_tcp.erl:recv/2`.
pub async fn socket_recv(inner: &SocketInner, length: usize) -> Result<Vec<u8>, std::io::Error> {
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

/// Close a socket via a cloned `SocketInner` handle.
///
/// Takes both halves; dropping them closes the underlying fd. This is the
/// deterministic drop-hook path (`gen_tcp:close/1`); an implicit drop of the
/// last `Arc` clone of either half achieves the same close on its own.
pub async fn socket_close(inner: &SocketInner) {
    // Signal the active-mode reader to stop before contending for the read-half
    // lock: if the reader is parked in `read().await`, the notify makes its
    // `select!` drop the read and release the lock so this `take()` proceeds.
    // `notify_one` latches a permit if the reader is not yet awaiting, so the
    // signal is not lost to a race between this call and the reader's next
    // `select!` registration.
    inner.shutdown.notify_one();
    let _ = inner.read_half.lock().await.take();
    let _ = inner.write_half.lock().await.take();
}
