use std::fmt;
use std::net::TcpStream;
use std::os::unix::io::AsFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{Adapter, AtomCacheStats, Connection, DFlags, DistEvent, DistMessage, PeerInfo};
use erly_symbols::NodeName;

use crate::blocking::driver::{self, BlockingDistState, DriverError};
use crate::blocking::error::DistBlockingError;
use crate::blocking::events::{DistConnectionEvent, DistConnectionStats};
use crate::blocking::waker::PipeWaker;

/// A fully-established Erlang distribution connection.
///
/// Owns the `TcpStream` and delegates all post-handshake I/O logic to the
/// shared `driver` module via [`BlockingDistState`]. The transport (`TcpStream`)
/// and state are kept separate so the TLS adapter can reuse the same driver
/// with a different transport type.
///
/// `DistConnection` is `Send + Sync`: all fields are `Send + Sync` and the
/// adapter holds no interior mutability. The driver methods (`poll`, `send`,
/// `close`) take `&mut self`, so concurrent calls from multiple threads
/// still require the caller to wrap with a `Mutex`; it is the `Send` bound
/// that lets such a mutex-wrapped connection be shared across threads,
/// because a `Mutex<T>` is `Sync` whenever `T: Send`.
/// The adapter does not spawn internal threads; the caller drives the
/// connection via [`DistConnection::poll`].
///
/// Reference: `lib/kernel/src/dist_util.erl` `con_loop`.
pub struct DistConnection {
    // `Option` so `into_inner` can take ownership without unsafe code.
    // Invariant: `Some` for the entire live lifetime; `None` only after
    // `into_inner` is called (at which point `Drop` is a no-op).
    pub(crate) socket: Option<TcpStream>,
    pub(crate) state: BlockingDistState,
    /// Read end of the wakeup descriptor (eventfd on Linux/Android/FreeBSD;
    /// socketpair read end elsewhere). Watched by the readiness wait inside
    /// `Adapter::poll` so `wake()` calls interrupt a blocked poll promptly.
    pub(crate) wakeup_rx: std::os::unix::io::OwnedFd,
    /// Write end of the wakeup descriptor, shared with [`PipeWaker`] clones via
    /// `Arc`. The adapter holds this so it can hand it to `waker()` calls.
    pub(crate) wakeup_tx: Arc<std::os::unix::io::OwnedFd>,
}

impl fmt::Debug for DistConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistConnection")
            .field("peer_info", &self.state.peer_info)
            .field("local_node_name", &self.state.local_node_name)
            .field("local_creation", &self.state.local_creation)
            .field("negotiated_flags", &self.state.negotiated_flags)
            .field("write_buf_len", &self.state.write_buf.len())
            .field("closed_signaled", &self.state.closed_signaled)
            .field("bytes_sent", &self.state.bytes_sent)
            .field("bytes_received", &self.state.bytes_received)
            .field("messages_sent", &self.state.messages_sent)
            .field("messages_received", &self.state.messages_received)
            .finish_non_exhaustive()
    }
}

impl DistConnection {
    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.state.peer_info()
    }

    /// The capability flags negotiated during the handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.state.negotiated_flags()
    }

    /// Atom-cache statistics for this connection, or `None` when
    /// `DFLAG_DIST_HDR_ATOM_CACHE` was not negotiated (no `'D'` header path).
    ///
    /// The fields carry [`AtomCacheStats`]'s documented meaning: outbound
    /// hits/misses count per-message encoder lookups (not every miss becomes
    /// a taught entry), inbound hits/misses count distribution-header
    /// cache-ref resolutions, and the `*_entries` fields report currently
    /// populated slots on each side.
    pub fn atom_cache_stats(&self) -> Option<AtomCacheStats> {
        self.state.atom_cache_stats()
    }

    /// This node's name as established by the handshake.
    ///
    /// For a dynamic-name (`DFLAG_NAME_ME`) connection this returns the name
    /// the acceptor assigned, not the `undefined@host` placeholder the
    /// initiator started with. For a static connection it is the configured
    /// local name.
    pub fn local_node_name(&self) -> &NodeName {
        self.state.local_node_name()
    }

    /// This node's creation as established by the handshake (the
    /// acceptor-assigned value on a dynamic-name connection).
    pub fn local_creation(&self) -> u32 {
        self.state.local_creation()
    }

    /// Register a [`crate::TrafficObserver`] to observe every frame
    /// this connection decodes or encodes, with the raw wire bytes. Intended
    /// for diagnostic tooling (conversation recorders, protocol tracers).
    pub fn set_traffic_observer(&mut self, observer: Arc<dyn crate::TrafficObserver>) {
        self.state.set_traffic_observer(observer);
    }

    /// Remove any registered traffic observer.
    pub fn clear_traffic_observer(&mut self) {
        self.state.clear_traffic_observer();
    }

    /// Number of bytes currently queued in the write buffer.
    pub fn pending_write_bytes(&self) -> usize {
        self.state.write_buf_len()
    }

    /// The net tick time currently in force for this connection.
    ///
    /// Starts at `ConnectOptions::tick.net_ticktime` and tracks every accepted
    /// [`Self::set_net_ticktime`] call. This is the value OTP's
    /// `net_kernel:get_net_ticktime/0` reports (in seconds).
    pub fn net_ticktime(&self) -> Duration {
        self.state.net_ticktime()
    }

    /// The interval at which keepalive ticks are sent:
    /// `net_ticktime / tick_intensity`.
    pub fn tick_interval(&self) -> Duration {
        self.state.tick_interval()
    }

    /// Change the net tick time on this live connection.
    ///
    /// `tick_intensity` is preserved and the tick interval is re-derived from
    /// it, exactly as OTP's `net_kernel:set_net_ticktime/2` does. The change
    /// takes effect on the next [`DistConnection::poll`] iteration: the tick
    /// decision, the readiness-wait slice, and the dead-peer deadline all read
    /// the new value. Because the method takes `&mut self` it can only be
    /// called between polls, so no poll in flight can observe a half-applied
    /// change; a poll already parked in the readiness wait does not return early, so
    /// the new cadence begins from the next call. A caller that needs a
    /// shortened cadence to take hold sooner than the current poll timeout can
    /// interrupt the parked poll through the adapter's `waker()`.
    ///
    /// The outstanding not-responding deadline is *rescaled*, not recomputed:
    /// the fraction already consumed carries across the change, so shortening
    /// the ticktime on a connection that has been quiet for a while can never
    /// declare it dead on the spot. That mirrors OTP, whose dead-peer
    /// detection counts consecutive missed ticks in the connection process and
    /// never resets that count on a ticktime change. See
    /// [`BlockingDistState::set_net_ticktime`] for the full derivation.
    ///
    /// This is the primitive OTP's `set_net_ticktime/2` transition protocol is
    /// built on, not the protocol itself: rounding the requested ticktime up
    /// to a multiple of the intensity, running an aux ticker at the faster of
    /// the two intervals for the transition period, deferring a *shortening*
    /// to the end of that period, and reporting `{ongoing_change_to, T}`
    /// meanwhile all belong to the caller driving a fleet of connections.
    /// [`DistConnection::health_check`] is the aux-tick primitive for that
    /// caller: it puts a probe on the wire on demand.
    ///
    /// [`BlockingDistState::set_net_ticktime`]: crate::blocking::BlockingDistState::set_net_ticktime
    ///
    /// # Errors
    ///
    /// Returns [`DistBlockingError::InvalidTickConfig`] when
    /// `net_ticktime / tick_intensity` would be under 1 ms, which would make
    /// every poll iteration tick; this mirrors OTP's own floor
    /// (`net_kernel.erl` clamps a requested ticktime below the intensity to
    /// `{I, 1}`: "Max 1 tick per millisecond implies that minimum net tick
    /// time equals intensity"). The connection is left unchanged in that case.
    /// A closed connection is *not* an error: the setter touches no transport,
    /// and the stored value is read only by paths that already return
    /// `Err(Closed)`.
    pub fn set_net_ticktime(&mut self, net_ticktime: Duration) -> Result<(), DistBlockingError> {
        self.state.set_net_ticktime(net_ticktime)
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
    pub fn stats(&self) -> DistConnectionStats {
        self.state.stats()
    }

    /// Encode `msg` and queue the resulting bytes for transmission.
    ///
    /// Attempts a best-effort flush immediately. Bytes that the OS does not
    /// accept (write would block) stay queued for the next [`DistConnection::poll`]
    /// call.
    ///
    /// Returns `Err(WriteBufferFull)` if bytes are already queued up to
    /// `TickConfig::max_pending_writes_bytes`. The watermark is decided before
    /// the message is encoded -- `Connection::send` advances the outbound atom
    /// cache as it encodes, and that mutation has no rollback -- so the buffer
    /// may overshoot the limit by at most one message, as OTP's does.
    ///
    /// Returns `Err(Closed)` immediately if the connection has already
    /// emitted a `DistEvent::Closed` (peer TCP FIN, dead-peer deadline, or
    /// a terminal write failure; the shared driver's terminal path covers
    /// all three). The TCP socket may still be technically open in the
    /// half-close sense, but any data written after `Closed` is silently lost.
    pub fn send(&mut self, msg: DistMessage) -> Result<(), DistBlockingError> {
        if self.state.closed_signaled {
            return Err(DistBlockingError::Closed);
        }
        let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
        driver::send(&mut self.state, socket, msg).map_err(Into::into)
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
    ) -> Result<(), DistBlockingError> {
        let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
        driver::send_blocking(
            &mut self.state,
            socket,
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
    pub fn health_check(&mut self, timeout: Duration) -> Result<Duration, DistBlockingError> {
        let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
        driver::health_check(&mut self.state, socket, self.wakeup_rx.as_fd(), timeout)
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
    /// 5. Reads available bytes from the socket.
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
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError> {
        let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
        driver::poll(&mut self.state, socket, self.wakeup_rx.as_fd(), timeout).map_err(Into::into)
    }

    /// Flush pending writes and close the connection gracefully.
    ///
    /// Best-effort: tries to flush queued writes before calling
    /// `shutdown(Write)`. A flush that cannot complete (the peer is not
    /// reading, or the socket errors) drops the residual; `Err` reports only
    /// the `shutdown(Write)` failure.
    ///
    /// The `Drop` impl calls this and ignores the result.
    pub fn close(mut self) -> Result<(), DistBlockingError> {
        self.close_in_place()
    }

    /// Surrender the underlying `TcpStream` and `Connection` to the caller
    /// when no driver-owned output bytes or inbound events are still queued.
    ///
    /// Returns `Err(Box::new(self))` untouched if buffered outbound bytes or
    /// unread inbound events remain, preserving ownership so the caller can
    /// flush or drain via `poll` before retrying extraction.
    ///
    /// On `Ok`, disables `Drop`-based shutdown: the caller becomes responsible
    /// for ticking, flushing, and eventually closing the socket. The socket is
    /// handed back in **blocking** mode. The driver keeps it non-blocking for
    /// the connection's whole life; restoring the mode on the way out means a
    /// caller that reads the surrendered stream directly sees the same
    /// `SO_RCVTIMEO` / `SO_SNDTIMEO`-bounded blocking socket the handshake
    /// left behind, rather than an unannounced `WouldBlock` on the first read.
    /// The restore is best-effort: it is the last thing this type does with
    /// the socket, and a failure has no error channel that would not also have
    /// to take the surrendered stream back.
    pub fn into_inner(mut self) -> Result<(TcpStream, Connection), Box<Self>> {
        if !self.state.write_buf.is_empty() || !self.state.event_queue.is_empty() {
            return Err(Box::new(self));
        }
        let socket = self
            .socket
            .take()
            .expect("into_inner called on already-closed DistConnection");
        let _ = socket.set_nonblocking(false);
        let connection = self
            .state
            .connection
            .take()
            .expect("into_inner called on already-closed DistConnection");
        // Drop sees socket as None and exits without touching anything.
        Ok((socket, connection))
    }

    /// Internal close that works on `&mut self` so `Drop` can call it.
    fn close_in_place(&mut self) -> Result<(), DistBlockingError> {
        let mut socket = match self.socket.take() {
            Some(s) => s,
            None => return Ok(()), // already closed (into_inner or double-drop)
        };
        driver::close(&mut self.state, &mut socket).map_err(|e| match e {
            DriverError::Write { source } => DistBlockingError::Write { source },
            // close() only returns Write; all other variants are unreachable here.
            other => Into::into(other),
        })
    }
}

impl Drop for DistConnection {
    fn drop(&mut self) {
        let _ = self.close_in_place();
    }
}

// The canonical `Adapter` trait lives in the sans-io tier of this crate so
// callers can name it without pulling in this crate's I/O machinery.
// Re-exported from lib.rs; the canonical
// `impl Adapter for DistConnection` lives here next to the type it impls.

impl Adapter for DistConnection {
    type Error = DistBlockingError;
    type Waker = PipeWaker;

    fn send(&mut self, msg: DistMessage) -> Result<(), DistBlockingError> {
        DistConnection::send(self, msg)
    }

    /// Poll for inbound events, blocking until `timeout` elapses, inbound
    /// data arrives, or `waker().wake()` is called.
    ///
    /// The readiness wait watches both the TCP socket and the wakeup pipe. A
    /// `wake()` call writes to the pipe, which causes the wait to return
    /// immediately; the driver drains the pipe and returns empty events so
    /// the caller (e.g. the dist pool's worker loop) can service pending
    /// commands without waiting out the full timeout.
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError> {
        let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
        driver::poll(&mut self.state, socket, self.wakeup_rx.as_fd(), timeout).map_err(Into::into)
    }

    fn waker(&self) -> PipeWaker {
        PipeWaker {
            tx: Arc::clone(&self.wakeup_tx),
        }
    }

    fn negotiated_flags(&self) -> DFlags {
        DistConnection::negotiated_flags(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocking::driver::BlockingDistState;
    use crate::blocking::tick::TickConfig;
    use crate::blocking::waker::WakeupPipe;
    use erly_symbols::NodeName;
    use std::net::TcpListener;

    fn dummy_connection() -> DistConnection {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let client = TcpStream::connect(addr).expect("connect");
        let (_server, _) = listener.accept().expect("accept");
        client.set_nonblocking(true).expect("nonblocking");
        let peer_info = PeerInfo {
            name: NodeName::parse("peer@127.0.0.1").expect("peer"),
            creation: 1,
        };
        let state = BlockingDistState::new(
            Connection::establish(DFlags::default(), 1, 1),
            peer_info,
            DFlags::default(),
            TickConfig::default(),
            std::time::Instant::now(),
            NodeName::parse("local@127.0.0.1").expect("local"),
            1,
        );
        let pipe = WakeupPipe::new().expect("wakeup pipe");
        DistConnection {
            socket: Some(client),
            state,
            wakeup_rx: pipe.rx,
            wakeup_tx: pipe.tx,
        }
    }

    #[test]
    fn into_inner_refuses_queued_output_or_events_and_preserves_ownership() {
        let mut conn = dummy_connection();
        conn.state.write_buf.extend_from_slice(b"pending");
        let mut conn = *conn
            .into_inner()
            .expect_err("non-empty write_buf must refuse extraction");
        assert_eq!(&conn.state.write_buf[..], b"pending");
        conn.state.write_buf.clear();

        conn.state.event_queue.push_back(DistEvent::Tick);
        let mut conn = *conn
            .into_inner()
            .expect_err("non-empty event_queue must refuse extraction");
        assert_eq!(conn.state.event_queue.len(), 1);
        conn.state.event_queue.clear();

        let (_socket, _codec) = conn
            .into_inner()
            .expect("empty queues must permit extraction");
    }
}
