//! `TlsDistConnection`: post-handshake distribution connection over TLS.
//!
//! Thin wrapper around `crate::blocking::BlockingDistState` and the
//! shared driver functions. The transport-specific type `TlsStream` lives here
//! alongside the `BlockingTransport` impl that lets the shared driver operate
//! over it.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::io::AsFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::blocking::{
    BlockingTransport, DistConnectionEvent, DistConnectionStats, PipeWaker, waker::WakeupPipe,
};
use crate::{DFlags, DistEvent, DistMessage, PeerInfo};
use erly_symbols::NodeName;

use crate::blocking::tls::error::TlsDistBlockingError;

// Re-export Adapter so callers can `use crate::blocking::tls::Adapter`
// interchangeably with `use crate::Adapter`.
pub use crate::blocking::Adapter;

// ---------------------------------------------------------------------------
// TlsDistConnectionStats
// ---------------------------------------------------------------------------

/// Cumulative statistics for a [`TlsDistConnection`].
///
/// Carries the shared `DistConnectionStats` shape under `inner` and adds
/// the TLS-specific snapshot fields alongside. The nested shape keeps the
/// common-field set in one place: when `DistConnectionStats` grows a new
/// counter, this struct picks it up automatically.
#[derive(Debug, Clone)]
pub struct TlsDistConnectionStats {
    /// Shared connection counters (byte / message / tick totals,
    /// lifecycle timestamps, negotiated flags, atom-cache stats).
    pub inner: DistConnectionStats,
    /// Negotiated TLS protocol version.
    pub tls_version: rustls::ProtocolVersion,
    /// Negotiated cipher suite.
    pub cipher_suite: rustls::SupportedCipherSuite,
}

/// Project the TLS stats snapshot to the common plaintext-compatible shape.
impl From<&TlsDistConnectionStats> for DistConnectionStats {
    fn from(s: &TlsDistConnectionStats) -> Self {
        s.inner.clone()
    }
}

// ---------------------------------------------------------------------------
// TlsStream -- type-erased wrapper over client / server StreamOwned
// ---------------------------------------------------------------------------

/// How long [`TlsStream::shutdown_write`] waits for the peer's `close_notify`
/// before abandoning the drain. Deliberately shorter than OTP's 5000 ms
/// `DEFAULT_TIMEOUT`: close should not block, and a live peer answers in
/// microseconds.
const CLOSE_NOTIFY_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// Type-erased TLS stream that can be either client-side or server-side.
///
/// Using an enum avoids generics on `TlsDistConnection` while still keeping
/// the two concrete types separate at construction.
pub(crate) enum TlsStream {
    Client(rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>),
    Server(rustls::StreamOwned<rustls::ServerConnection, std::net::TcpStream>),
}

impl TlsStream {
    pub fn get_ref_tcp(&self) -> &std::net::TcpStream {
        match self {
            TlsStream::Client(s) => s.get_ref(),
            TlsStream::Server(s) => s.get_ref(),
        }
    }

    pub fn tls_version(&self) -> Option<rustls::ProtocolVersion> {
        match self {
            TlsStream::Client(s) => s.conn.protocol_version(),
            TlsStream::Server(s) => s.conn.protocol_version(),
        }
    }

    pub fn cipher_suite(&self) -> Option<rustls::SupportedCipherSuite> {
        match self {
            TlsStream::Client(s) => s.conn.negotiated_cipher_suite(),
            TlsStream::Server(s) => s.conn.negotiated_cipher_suite(),
        }
    }

    pub fn peer_certificates(&self) -> Option<&[rustls::pki_types::CertificateDer<'static>]> {
        match self {
            TlsStream::Client(s) => s.conn.peer_certificates(),
            TlsStream::Server(s) => s.conn.peer_certificates(),
        }
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            TlsStream::Client(s) => s.read(buf),
            TlsStream::Server(s) => s.read(buf),
        }
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            TlsStream::Client(s) => s.write(buf),
            TlsStream::Server(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            TlsStream::Client(s) => s.flush(),
            TlsStream::Server(s) => s.flush(),
        }
    }
}

impl BlockingTransport for TlsStream {
    /// Toggle `O_NONBLOCK` on the TCP socket beneath the TLS record layer.
    ///
    /// rustls is sans-io: `StreamOwned` propagates whatever the socket returns,
    /// so a non-blocking socket surfaces as `WouldBlock` out of `read` / `write`
    /// with the partially-consumed record retained inside the `Connection`.
    /// That is exactly the contract the shared driver expects.
    fn set_nonblocking(&mut self, nonblocking: bool) -> io::Result<()> {
        match self {
            TlsStream::Client(s) => s.sock.set_nonblocking(nonblocking),
            TlsStream::Server(s) => s.sock.set_nonblocking(nonblocking),
        }
    }

    /// The underlying TCP socket fd.
    ///
    /// The readiness wait watches this alongside the wakeup pipe to detect when
    /// TLS data is available at the TCP layer. Once the TCP socket is readable,
    /// `TlsStream::read` drives the rustls decrypt path internally.
    fn socket_fd(&self) -> std::os::unix::io::BorrowedFd<'_> {
        match self {
            TlsStream::Client(s) => s.sock.as_fd(),
            TlsStream::Server(s) => s.sock.as_fd(),
        }
    }

    /// Half-close the write side of the connection.
    ///
    /// rustls's `StreamOwned` does not expose a direct half-close. The
    /// graceful shutdown for TLS is: send a `close_notify` alert, flush it to
    /// the peer, then half-close the underlying TCP write side.
    /// `conn.send_close_notify()` queues the alert;
    /// `conn.complete_io(&mut sock)` drives it onto the wire. The TCP
    /// `shutdown(Write)` signals EOF on the plaintext side after the TLS
    /// record is flushed.
    ///
    /// Record completion runs a single `complete_io` pass before the TCP
    /// half-close: rustls loops its writes internally until the record layer
    /// has nothing pending or the non-blocking socket refuses more, so the
    /// socket refusing further writes is the best-effort terminal path (the
    /// TCP FIN below still follows). Transport errors are propagated as this
    /// method's `Err`, not discarded: `close` reports exactly the error this
    /// path returns, so a close_notify that never made it out is visible to
    /// the caller instead of silently lost.
    ///
    /// After the write half-close, the peer's `close_notify` is drained from
    /// the read side against a bounded 500 ms deadline. Close should not block,
    /// and a live peer sends `close_notify` within microseconds; OTP's own
    /// drain uses the longer 5000 ms `DEFAULT_TIMEOUT`. Drain errors are not
    /// fatal (the close is already in progress), so they are discarded.
    ///
    /// The socket is non-blocking here, so the deadline comes from
    /// `poll(2)` rather than a temporary `SO_RCVTIMEO`. `WouldBlock` on this
    /// path means "nothing yet, keep waiting until the deadline", not
    /// "give up" -- collapsing the two would end the drain on the first empty
    /// read and defeat the wait entirely.
    fn shutdown_write(&mut self) -> io::Result<()> {
        // Macro-like helper to avoid repeating the drain logic for each arm.
        macro_rules! do_shutdown {
            ($s:expr) => {{
                $s.conn.send_close_notify();
                // Drive the queued close_notify onto the wire with one
                // `complete_io` pass: rustls loops its writes internally
                // until the record layer has nothing pending or the
                // non-blocking socket refuses more, so no retry bound is
                // needed. `WouldBlock` leaves the best-effort path to the
                // TCP half-close below; `Interrupted` retries the pass; a
                // real transport error is propagated -- `close` reports
                // exactly the error this path returns, so a close_notify
                // that never made it out is visible to the caller instead
                // of silently lost.
                loop {
                    match $s.conn.complete_io(&mut $s.sock) {
                        Ok(_) => break,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) => return Err(e),
                    }
                }
                $s.sock.shutdown(Shutdown::Write)?;

                // Bounded drain of the peer's close_notify. 500 ms is erly's
                // deliberately-shorter limit (close should not block; a live
                // peer sends close_notify within microseconds). Failure
                // (deadline, broken pipe) is intentionally ignored -- the close
                // is already in progress and a drain error does not change the
                // outcome for the caller.
                let deadline = Instant::now() + CLOSE_NOTIFY_DRAIN_TIMEOUT;
                let mut drain_buf = [0u8; 256];
                loop {
                    // Elapsed-time check on every iteration, not only when a
                    // read would block: a peer that keeps sending (or a
                    // repeated `Interrupted`) must not extend the drain past
                    // the stated bound.
                    if Instant::now() >= deadline {
                        break;
                    }
                    match $s.read(&mut drain_buf) {
                        Ok(0) => break, // EOF: the peer is done
                        Ok(_) => {}     // discard peer bytes until EOF or error
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            let readable =
                                crate::blocking::wait_readable_until($s.sock.as_fd(), deadline);
                            if !matches!(readable, Ok(true)) {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                Ok(())
            }};
        }

        match self {
            TlsStream::Client(s) => do_shutdown!(s),
            TlsStream::Server(s) => do_shutdown!(s),
        }
    }
}

// ---------------------------------------------------------------------------
// TlsDistConnection
// ---------------------------------------------------------------------------

/// A fully-established Erlang distribution connection over TLS.
///
/// Owns the `TlsStream` transport and delegates all post-handshake I/O loop
/// logic to the shared `crate::blocking::driver` module via
/// [`BlockingDistState`](crate::blocking::BlockingDistState). The TLS-specific snapshot fields
/// (`tls_version`, `cipher_suite`) are cached at construction from the
/// post-handshake stream state.
///
/// Created by [`crate::blocking::tls::connect`] (initiator) or [`crate::blocking::tls::TlsListener::accept`]
/// (acceptor). The caller cannot tell which role a `TlsDistConnection` was
/// established in; the post-handshake surface is identical.
///
/// Drive via `poll` / `send`. Implements [`Adapter`] so a caller with a
/// generic driver that takes `impl Adapter` can swap transports without
/// code changes.
///
/// Reference: `lib/kernel/src/dist_util.erl` `con_loop`.
pub struct TlsDistConnection {
    // `Option` so `Drop` can take ownership without unsafe code.
    // Invariant: `Some` for the entire live lifetime; `None` only after
    // `close` or `drop` runs.
    stream: Option<TlsStream>,
    state: crate::blocking::BlockingDistState,
    // TLS-specific snapshot fields captured once at construction from the
    // post-handshake stream; the connection is only built after the TLS
    // handshake completes so these are always populated.
    tls_version: rustls::ProtocolVersion,
    cipher_suite: rustls::SupportedCipherSuite,
    /// Read end of the wakeup descriptor. Watched by the readiness wait inside
    /// `Adapter::poll` so `wake()` calls interrupt a blocked poll promptly.
    wakeup_rx: std::os::unix::io::OwnedFd,
    /// Write end of the wakeup descriptor, shared with [`PipeWaker`] clones.
    wakeup_tx: Arc<std::os::unix::io::OwnedFd>,
}

impl fmt::Debug for TlsDistConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsDistConnection")
            .field("peer_info", self.state.peer_info())
            .field("negotiated_flags", &self.state.negotiated_flags())
            .field("write_buf_len", &self.state.write_buf_len())
            .field("tls_version", &self.tls_version)
            .finish_non_exhaustive()
    }
}

impl TlsDistConnection {
    /// Construct a `TlsDistConnection` from its constituent parts.
    ///
    /// Called by `connect` and `TlsListener::accept` after both the TLS
    /// and dist handshakes complete.
    ///
    /// This is the single point where a TLS connection crosses from the
    /// handshake's blocking, `SO_RCVTIMEO`-bounded socket into the shared
    /// driver's non-blocking one, so the mode flip lives here: once, on the
    /// way in. A failure is fatal to the connection -- every driver function
    /// is written against non-blocking semantics -- so it surfaces as
    /// `SocketOption` instead of being discarded.
    pub(crate) fn build(
        mut stream: TlsStream,
        state: crate::blocking::BlockingDistState,
    ) -> Result<Self, TlsDistBlockingError> {
        stream
            .set_nonblocking(true)
            .map_err(|source| TlsDistBlockingError::SocketOption {
                option: "nonblocking",
                source,
            })?;
        let tls_version = stream
            .tls_version()
            .expect("TLS version invariant: connection only built after handshake completes");
        let cipher_suite = stream
            .cipher_suite()
            .expect("cipher suite invariant: connection only built after handshake completes");

        let wakeup = WakeupPipe::new().map_err(|source| TlsDistBlockingError::SocketOption {
            option: "wakeup",
            source,
        })?;
        Ok(TlsDistConnection {
            stream: Some(stream),
            state,
            tls_version,
            cipher_suite,
            wakeup_rx: wakeup.rx,
            wakeup_tx: wakeup.tx,
        })
    }

    // -----------------------------------------------------------------------
    // Accessors
    // -----------------------------------------------------------------------

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.state.peer_info()
    }

    /// The capability flags negotiated during the dist handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.state.negotiated_flags()
    }

    /// Register a [`crate::TrafficObserver`] to observe every frame
    /// this connection decodes or encodes, with the raw wire bytes. Intended
    /// for diagnostic tooling (conversation recorders, protocol tracers).
    pub fn set_traffic_observer(&mut self, observer: std::sync::Arc<dyn crate::TrafficObserver>) {
        self.state.set_traffic_observer(observer);
    }

    /// Remove any registered traffic observer.
    pub fn clear_traffic_observer(&mut self) {
        self.state.clear_traffic_observer();
    }

    /// This node's name as established by the handshake.
    ///
    /// For a dynamic-name (`DFLAG_NAME_ME`) connection this is the name the
    /// acceptor assigned, not the `undefined@host` placeholder the initiator
    /// started with. For a static connection it is the configured local name.
    pub fn local_node_name(&self) -> &NodeName {
        self.state.local_node_name()
    }

    /// This node's creation as established by the handshake (the
    /// acceptor-assigned value on a dynamic-name connection).
    pub fn local_creation(&self) -> u32 {
        self.state.local_creation()
    }

    /// The TLS protocol version negotiated during the TLS handshake.
    pub fn negotiated_tls_version(&self) -> rustls::ProtocolVersion {
        self.tls_version
    }

    /// The cipher suite negotiated during the TLS handshake.
    pub fn negotiated_cipher_suite(&self) -> rustls::SupportedCipherSuite {
        self.cipher_suite
    }

    /// The peer's leaf certificate, as presented during the TLS handshake.
    ///
    /// Returns the first element of the peer certificate chain (the end-entity
    /// certificate). `None` when the peer presented no certificate, which is
    /// the ordinary case for a client peer: the listener-side modes
    /// `TlsServerMode::ServerAuth` and `TlsServerMode::Insecure` request no
    /// client certificate, so the accepted side sees none. Also `None` after
    /// the connection has been closed (the stream has been taken on drop).
    ///
    /// OTP equivalent: `ssl:peercert/1`. rustls retains the negotiated peer
    /// certificate chain for the connection's lifetime via
    /// `CommonState::peer_certificates()`, accessible through `.conn` on the
    /// `StreamOwned` wrapper.
    pub fn peer_certificate(&self) -> Option<&rustls::pki_types::CertificateDer<'static>> {
        self.stream.as_ref()?.peer_certificates()?.first()
    }

    /// Number of bytes currently queued in the write buffer.
    pub fn pending_write_bytes(&self) -> usize {
        self.state.write_buf_len()
    }

    /// The current dead-peer timeout for this live TLS connection.
    pub fn net_ticktime(&self) -> Duration {
        self.state.net_ticktime()
    }

    /// The current keepalive cadence, `net_ticktime / tick_intensity`.
    pub fn tick_interval(&self) -> Duration {
        self.state.tick_interval()
    }

    /// Change the dead-peer timeout and periodic tick cadence in place.
    ///
    /// This is the per-connection primitive beneath OTP's fleet-level
    /// `net_kernel:set_net_ticktime/2` transition protocol. It preserves the
    /// configured tick intensity and rescales the outstanding dead-peer
    /// deadline just like the plaintext blocking adapter.
    ///
    /// # Errors
    ///
    /// Returns [`TlsDistBlockingError::InvalidTickConfig`] without changing
    /// the connection when the new cadence would be under one millisecond.
    pub fn set_net_ticktime(&mut self, net_ticktime: Duration) -> Result<(), TlsDistBlockingError> {
        self.state
            .set_net_ticktime(net_ticktime)
            .map_err(|_| TlsDistBlockingError::InvalidTickConfig {
                reason: "net_ticktime / tick_intensity must be at least 1ms; increase net_ticktime or decrease tick_intensity",
            })
    }

    /// Drain and return all queued lifecycle events.
    ///
    /// The internal queue is bounded at 4096 entries; the oldest entry is
    /// dropped when the queue is full. Call this periodically to avoid
    /// missing events under sustained load.
    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent> {
        self.state.drain_lifecycle_events()
    }

    /// Return a snapshot of cumulative connection statistics.
    pub fn stats(&self) -> TlsDistConnectionStats {
        TlsDistConnectionStats {
            inner: self.state.stats(),
            tls_version: self.tls_version,
            cipher_suite: self.cipher_suite,
        }
    }

    // -----------------------------------------------------------------------
    // Public API
    // -----------------------------------------------------------------------

    /// Encode `msg` and queue the resulting bytes for transmission.
    ///
    /// Attempts a best-effort flush immediately. Bytes that the OS / TLS
    /// record layer does not accept stay queued for the next `poll` call.
    ///
    /// Returns `Err(WriteBufferFull)` if bytes are already queued up to
    /// `TickConfig::max_pending_writes_bytes`. The watermark is decided before
    /// the message is encoded -- `Connection::send` advances the outbound atom
    /// cache as it encodes, and that mutation has no rollback -- so the buffer
    /// may overshoot the limit by at most one message, as OTP's does.
    pub fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistBlockingError> {
        let stream = self.stream.as_mut().ok_or(TlsDistBlockingError::Closed)?;
        crate::blocking::driver::send(&mut self.state, stream, msg).map_err(Into::into)
    }

    /// Block until `msg` is fully written to the socket or `deadline` passes.
    ///
    /// Waits for room under `TickConfig::max_pending_writes_bytes`, encodes
    /// the message once, queues it, then loops flushing until the write
    /// buffer drains or the deadline is reached. Returns
    /// `Err(Timeout { stage: Write })` if the deadline expires -- either
    /// while waiting for room or while flushing.
    ///
    /// A full write buffer is backpressure here, not a failure: unlike
    /// [`Self::send`], this never returns `Err(WriteBufferFull)`. That
    /// mirrors OTP, where a sender past `+zdbbl` is suspended and later
    /// resumed rather than failed.
    pub fn send_blocking(
        &mut self,
        msg: DistMessage,
        deadline: Instant,
    ) -> Result<(), TlsDistBlockingError> {
        let stream = self.stream.as_mut().ok_or(TlsDistBlockingError::Closed)?;
        crate::blocking::driver::send_blocking(
            &mut self.state,
            stream,
            self.wakeup_rx.as_fd(),
            msg,
            deadline,
        )
        .map_err(Into::into)
    }

    /// Send a minimal health-check probe to the peer's `rex` server and
    /// wait for the correlated reply.
    ///
    /// Sends a `{$gen_call, {FromPid, Tag}, {call, erlang, node, [], user}}`
    /// `RegSend` to `rex`, where `Tag` is the `[alias | Ref]` shape
    /// `gen_server` answers, and waits within `timeout` for a reply carrying
    /// that tag, addressed to the probe's alias or pid (either destination
    /// correlates). Unrelated application messages that arrive during the
    /// probe window are preserved in FIFO order and delivered by the next
    /// `poll`.
    ///
    /// Success requires the correlated reply body to be exactly the clean
    /// `erlang:node/0` result (the peer's node name atom).
    ///
    /// Returns the elapsed round-trip time on success, or:
    /// - `Err(Timeout { HealthCheck })` if no correlated reply arrives
    ///   within `timeout`.
    /// - `Err(HealthCheckMismatch)` if the probe's own reply is a
    ///   `{badrpc, _}` term (the peer's rex worker failed) or any other
    ///   body that is not the peer's node name.
    /// - `Err(Closed)` if the connection closes during the probe window
    ///   (peer drop, transport failure, or a malformed frame, which the
    ///   driver folds into a closure event); the closure event is re-queued
    ///   for the next `poll`.
    /// - Errors from sending the probe itself (encode or socket write
    ///   failures, including a full write buffer) propagate unchanged.
    pub fn health_check(&mut self, timeout: Duration) -> Result<Duration, TlsDistBlockingError> {
        let stream = self.stream.as_mut().ok_or(TlsDistBlockingError::Closed)?;
        crate::blocking::driver::health_check(
            &mut self.state,
            stream,
            self.wakeup_rx.as_fd(),
            timeout,
        )
        .map_err(Into::into)
    }

    /// Drive the connection for up to `timeout`.
    ///
    /// In one call:
    /// 1. Returns any buffered events immediately.
    /// 2. Checks the dead-peer deadline (`net_ticktime` after the last inbound
    ///    read, rescaled by any live `set_net_ticktime` change).
    /// 3. Flushes the write buffer opportunistically.
    /// 4. Sends a tick frame if the tick interval has elapsed.
    /// 5. Reads available bytes from the TLS stream.
    /// 6. Feeds read bytes through `Connection::feed_bytes`.
    /// 7. Loops until `timeout` elapses or at least one event is ready.
    ///
    /// Returns `Ok(Vec<DistEvent>)`, possibly empty: when `timeout` elapsed
    /// without inbound data, or when only the waker fired (a wake-only poll
    /// returns an empty batch so the caller can drain its own queue). The
    /// first observation of a terminal condition (dead-peer deadline, peer
    /// drop, transport failure) returns `Ok` with `DistEvent::Closed { .. }`
    /// in the batch. On later calls the dead-peer deadline check runs before
    /// the closed-state check, so the error is `PeerNotResponding` when the
    /// deadline has expired and `Closed` otherwise.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, TlsDistBlockingError> {
        let stream = self.stream.as_mut().ok_or(TlsDistBlockingError::Closed)?;
        crate::blocking::driver::poll(&mut self.state, stream, self.wakeup_rx.as_fd(), timeout)
            .map_err(Into::into)
    }

    /// Flush pending writes and close the TLS connection gracefully.
    ///
    /// Best-effort: tries to flush queued writes before sending a TLS
    /// `close_notify` and half-closing the TCP write side.
    /// Returns `Err` if the flush or shutdown errors.
    ///
    /// The `Drop` impl calls this and ignores the result.
    pub fn close(mut self) -> Result<(), TlsDistBlockingError> {
        self.close_in_place()
    }

    /// Internal close that works on `&mut self` so `Drop` can call it.
    fn close_in_place(&mut self) -> Result<(), TlsDistBlockingError> {
        let mut stream = match self.stream.take() {
            Some(s) => s,
            None => return Ok(()), // already closed (double-drop or after close())
        };
        crate::blocking::driver::close(&mut self.state, &mut stream).map_err(Into::into)
    }
}

impl Drop for TlsDistConnection {
    fn drop(&mut self) {
        let _ = self.close_in_place();
    }
}

impl Adapter for TlsDistConnection {
    type Error = TlsDistBlockingError;
    type Waker = PipeWaker;

    fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistBlockingError> {
        TlsDistConnection::send(self, msg)
    }

    /// Poll for inbound events, blocking until `timeout` elapses, TLS data
    /// arrives, or `waker().wake()` is called.
    ///
    /// Waits over the underlying TCP socket fd and the wakeup pipe.
    /// A `wake()` call interrupts the blocked select promptly, allowing the
    /// dist pool worker to drain its command queue without waiting the full
    /// timeout. Closure follows the same contract as
    /// [`TlsDistConnection::poll`]: the first terminal observation returns
    /// `Ok` with `DistEvent::Closed` in the batch, later calls return the
    /// typed error. Mirrors the same wake-up contract as `DistConnection::poll`.
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, TlsDistBlockingError> {
        let stream = self.stream.as_mut().ok_or(TlsDistBlockingError::Closed)?;
        crate::blocking::driver::poll(&mut self.state, stream, self.wakeup_rx.as_fd(), timeout)
            .map_err(Into::into)
    }

    fn waker(&self) -> PipeWaker {
        PipeWaker::from_tx(Arc::clone(&self.wakeup_tx))
    }

    fn negotiated_flags(&self) -> DFlags {
        TlsDistConnection::negotiated_flags(self)
    }
}
