//! Async I/O helpers for the tokio distribution adapter.
//!
//! Provides `AsyncTransport`, an abstraction over `tokio::net::TcpStream`
//! for the send/receive loop. Plain TCP only; TLS lives in a sibling crate.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use bytes::BytesMut;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use erly_erldist::{
    AtomCacheStats, Connection, DFlag, DFlags, DistError, DistEvent, DistMessage, NodeDownReason,
    PeerInfo, TrafficObserver,
};
use erly_symbols::NodeName;

use crate::error::DistTokioError;
use crate::events::{DistConnectionEvent, DistConnectionStats};
use crate::options::ConnectOptions;

pub(crate) const LIFECYCLE_QUEUE_CAPACITY: usize = 4096;

// ---------------------------------------------------------------------------
// AsyncDistState
// ---------------------------------------------------------------------------

/// Post-handshake state for the tokio distribution adapter.
///
/// Holds every field the async I/O loop needs except the transport itself,
/// mirroring `erly_erldist_blocking::BlockingDistState` at the conceptual
/// level. The transport is `tokio::net::TcpStream` and lives in
/// [`AsyncTransport`].
pub(crate) struct AsyncDistState {
    pub(crate) connection: Option<Connection>,
    pub(crate) peer_info: PeerInfo,
    pub(crate) negotiated_flags: DFlags,
    pub(crate) net_ticktime: Duration,
    pub(crate) tick_interval: Duration,
    pub(crate) max_pending_writes_bytes: usize,
    pub(crate) backpressure_warn_pct: u8,
    pub(crate) backpressure_recover_pct: u8,
    pub(crate) last_write_at: Instant,
    pub(crate) last_read_at: Instant,
    pub(crate) event_queue: VecDeque<DistEvent>,
    pub(crate) lifecycle_queue: VecDeque<DistConnectionEvent>,
    pub(crate) closed_signaled: bool,
    pub(crate) bytes_sent: u64,
    pub(crate) bytes_received: u64,
    /// Snapshot of `bytes_received` taken when the most recent tick was sent.
    ///
    /// Used by `should_send_tick` to detect whether anything has been read
    /// since the last tick: if `bytes_received == bytes_received_at_last_tick`,
    /// nothing arrived and a hidden peer must be driven with a tick even when
    /// `write_buf` has pending bytes.
    pub(crate) bytes_received_at_last_tick: u64,
    pub(crate) messages_sent: u64,
    pub(crate) messages_received: u64,
    pub(crate) ticks_sent: u64,
    pub(crate) ticks_received: u64,
    pub(crate) last_event_at: Option<Instant>,
    pub(crate) connected_at: Instant,
    pub(crate) backpressure_warned: bool,
    pub(crate) local_node_name: NodeName,
    pub(crate) local_creation: u32,
    /// Write buffer; bytes not yet flushed to the socket.
    pub(crate) write_buf: Vec<u8>,
    pub(crate) read_buf: BytesMut,
}

impl AsyncDistState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        connection: Connection,
        peer_info: PeerInfo,
        negotiated_flags: DFlags,
        options: &ConnectOptions,
        now: Instant,
        local_node_name: NodeName,
        local_creation: u32,
    ) -> Self {
        let mut lifecycle_queue = VecDeque::new();
        lifecycle_queue.push_back(DistConnectionEvent::HandshakeBegin);
        lifecycle_queue.push_back(DistConnectionEvent::HandshakeComplete {
            peer: peer_info.name.clone(),
            peer_creation: peer_info.creation,
        });

        Self {
            connection: Some(connection),
            peer_info,
            negotiated_flags,
            net_ticktime: options.net_ticktime,
            tick_interval: options.tick_interval(),
            max_pending_writes_bytes: options.max_pending_writes_bytes,
            backpressure_warn_pct: options.backpressure_warn_pct,
            backpressure_recover_pct: options.backpressure_recover_pct,
            last_write_at: now,
            last_read_at: now,
            event_queue: VecDeque::new(),
            lifecycle_queue,
            closed_signaled: false,
            bytes_sent: 0,
            bytes_received: 0,
            bytes_received_at_last_tick: 0,
            messages_sent: 0,
            messages_received: 0,
            ticks_sent: 0,
            ticks_received: 0,
            last_event_at: None,
            connected_at: now,
            backpressure_warned: false,
            local_node_name,
            local_creation,
            write_buf: Vec::new(),
            read_buf: BytesMut::with_capacity(4096),
        }
    }

    pub(crate) fn peer_info(&self) -> &PeerInfo {
        &self.peer_info
    }

    pub(crate) fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }

    pub(crate) fn atom_cache_stats(&self) -> Option<AtomCacheStats> {
        self.connection.as_ref().and_then(|c| c.atom_cache_stats())
    }

    pub(crate) fn local_node_name(&self) -> &NodeName {
        &self.local_node_name
    }

    pub(crate) fn local_creation(&self) -> u32 {
        self.local_creation
    }

    pub(crate) fn write_buf_len(&self) -> usize {
        self.write_buf.len()
    }

    pub(crate) fn set_traffic_observer(&mut self, observer: std::sync::Arc<dyn TrafficObserver>) {
        if let Some(c) = self.connection.as_mut() {
            c.set_traffic_observer(observer);
        }
    }

    pub(crate) fn clear_traffic_observer(&mut self) {
        if let Some(c) = self.connection.as_mut() {
            c.clear_traffic_observer();
        }
    }

    pub(crate) fn drain_lifecycle_events(&mut self) -> Vec<DistConnectionEvent> {
        self.lifecycle_queue.drain(..).collect()
    }

    pub(crate) fn stats(&self) -> DistConnectionStats {
        DistConnectionStats {
            bytes_sent: self.bytes_sent,
            bytes_received: self.bytes_received,
            messages_sent: self.messages_sent,
            messages_received: self.messages_received,
            ticks_sent: self.ticks_sent,
            ticks_received: self.ticks_received,
            last_event_at: self.last_event_at,
            connected_at: self.connected_at,
            current_pending_write_bytes: self.write_buf.len(),
            negotiated_flags: self.negotiated_flags,
            atom_cache: self.connection.as_ref().and_then(|c| c.atom_cache_stats()),
        }
    }

    pub(crate) fn push_lifecycle(&mut self, event: DistConnectionEvent) {
        if self.lifecycle_queue.len() >= LIFECYCLE_QUEUE_CAPACITY {
            self.lifecycle_queue.pop_front();
        }
        self.lifecycle_queue.push_back(event);
    }

    pub(crate) fn check_backpressure(&mut self) {
        let cap = self.max_pending_writes_bytes;
        let len = self.write_buf.len();
        let warn_threshold = cap * self.backpressure_warn_pct as usize / 100;
        let recover_threshold = cap * self.backpressure_recover_pct as usize / 100;

        if !self.backpressure_warned && len > warn_threshold {
            self.push_lifecycle(DistConnectionEvent::BackpressureWarning {
                pending_bytes: len,
                threshold: warn_threshold,
            });
            self.backpressure_warned = true;
        } else if self.backpressure_warned && len < recover_threshold {
            self.push_lifecycle(DistConnectionEvent::BackpressureRecovered);
            self.backpressure_warned = false;
        }
    }

    /// Encode a message and queue its bytes for transmission.
    ///
    /// Returns `Err(WriteBufferFull)` if the buffer would overflow,
    /// `Err(Closed)` if already closed, `Err(EncodeOnSend)` on codec error.
    pub(crate) fn enqueue_message(&mut self, msg: DistMessage) -> Result<(), DistTokioError> {
        if self.closed_signaled {
            return Err(DistTokioError::Closed);
        }
        let conn = self.connection.as_mut().ok_or(DistTokioError::Closed)?;

        let encoded = conn.send(msg).map_err(DistTokioError::EncodeOnSend)?;

        let new_len = self.write_buf.len() + encoded.len();
        if new_len > self.max_pending_writes_bytes {
            return Err(DistTokioError::WriteBufferFull {
                pending_bytes: new_len,
            });
        }

        self.write_buf.extend_from_slice(&encoded);
        self.check_backpressure();
        self.messages_sent += 1;
        Ok(())
    }

    /// Feed received bytes into the codec; return decoded events.
    pub(crate) fn feed_bytes(&mut self, data: &[u8]) -> Vec<DistEvent> {
        let conn = match self.connection.as_mut() {
            Some(c) => c,
            None => return vec![],
        };
        self.bytes_received += data.len() as u64;
        self.last_read_at = Instant::now();
        self.last_event_at = Some(self.last_read_at);
        conn.feed_bytes(data)
    }

    /// Signal closure: set `closed_signaled`, emit `DistEvent::Closed`, push
    /// lifecycle event. Returns the events vec with `Closed` appended.
    pub(crate) fn signal_closed(
        &mut self,
        reason: NodeDownReason,
        mut events: Vec<DistEvent>,
    ) -> Vec<DistEvent> {
        if !self.closed_signaled {
            self.closed_signaled = true;
            self.push_lifecycle(DistConnectionEvent::PeerClosed {
                reason: reason.clone(),
            });
            self.push_lifecycle(DistConnectionEvent::Closed);
            events.push(DistEvent::Closed { reason });
        }
        events
    }

    /// Process a `BadFrame` event: signal closed and wrap error.
    pub(crate) fn signal_bad_frame(&mut self, source: DistError) -> DistTokioError {
        self.signal_closed(NodeDownReason::ConnectionClosed, vec![]);
        DistTokioError::DecodeAfterHandshake(source)
    }

    /// Drain `event_queue`, counting ticks and emitting `TickReceived`
    /// lifecycle events for each. Returns the consumer-visible events.
    ///
    /// Used by `poll` so that ticks arriving via the remainder path (pipelined
    /// bytes after the final handshake frame, pushed into `event_queue` by
    /// `build_dist_connection`) are counted even when the early-return branch
    /// is taken before any read happens.
    pub(crate) fn drain_event_queue_counted(&mut self) -> Vec<DistEvent> {
        let raw: Vec<DistEvent> = self.event_queue.drain(..).collect();
        let mut out = Vec::with_capacity(raw.len());
        for event in raw {
            match event {
                DistEvent::Tick => {
                    self.ticks_received += 1;
                    self.push_lifecycle(DistConnectionEvent::TickReceived);
                    // Ticks are not surfaced to the consumer.
                }
                other => {
                    if matches!(other, DistEvent::Closed { .. }) {
                        self.closed_signaled = true;
                    } else {
                        self.messages_received += 1;
                    }
                    out.push(other);
                }
            }
        }
        out
    }

    /// Check if net_ticktime has expired (peer not responding).
    pub(crate) fn is_peer_not_responding(&self) -> bool {
        self.last_read_at.elapsed() > self.net_ticktime
    }

    /// Whether the negotiated peer flags indicate a hidden (non-published) peer.
    ///
    /// OTP's `need_to_tick/4` clause 3 applies to hidden peers: `DFLAG_PUBLISHED`
    /// not set in negotiated flags means the peer is hidden and only generates
    /// ticks when it receives one from us (`dist_util.erl:~1171`). We must
    /// drive it with a tick even during active writes; otherwise the hidden peer
    /// may declare us dead before the writes complete.
    pub(crate) fn peer_is_hidden(&self) -> bool {
        !self.negotiated_flags.contains(DFlag::Published)
    }

    /// Check if a tick should be sent.
    ///
    /// Implements OTP `dist_util:need_to_tick/4` (`dist_util.erl:1231-1238`):
    ///
    /// - Clause 1/2: nothing written AND empty send queue -> tick.
    /// - Clause 3: hidden peer AND nothing read since last tick -> tick
    ///   (even with pending writes; a hidden node only ticks reactively).
    /// - Otherwise: don't tick.
    ///
    /// The elapsed-timer guard (one tick-interval) runs first; no clause is
    /// evaluated until the interval has elapsed.
    pub(crate) fn should_send_tick(&self) -> bool {
        if self.last_write_at.elapsed() < self.tick_interval {
            return false;
        }
        // Clauses 1 and 2: nothing pending -> tick unconditionally.
        if self.write_buf.is_empty() {
            return true;
        }
        // Clause 3: hidden peer with no new data read since the last tick.
        // publish_type derives from DFLAG_PUBLISHED (dist_util.erl:~915-921).
        if self.peer_is_hidden() && self.bytes_received == self.bytes_received_at_last_tick {
            return true;
        }
        false
    }

    /// Encode a tick frame and queue it.
    pub(crate) fn enqueue_tick(&mut self) -> Result<(), DistTokioError> {
        let conn = self.connection.as_mut().ok_or(DistTokioError::Closed)?;
        let tick_bytes = conn.send_tick();
        self.write_buf.extend_from_slice(&tick_bytes);
        self.last_write_at = Instant::now();
        self.bytes_received_at_last_tick = self.bytes_received;
        self.ticks_sent += 1;
        self.push_lifecycle(DistConnectionEvent::TickSent);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Async I/O helpers for TcpStream
// ---------------------------------------------------------------------------

/// Flush the state's write buffer to the stream, returning only when every
/// byte has landed or an error occurs.
///
/// Uses `write_all`, which loops internally until all bytes are written.
/// Returns `Ok(())` only when every byte in `state.write_buf` has been
/// delivered to the OS. On failure the caller receives the typed
/// `DistTokioError::Write(io::Error)` and is expected to map it to
/// `Closed` and `SendNetTickFailed` as appropriate.
pub(crate) async fn flush_write_buf(
    stream: &mut TcpStream,
    state: &mut AsyncDistState,
) -> Result<(), DistTokioError> {
    if state.write_buf.is_empty() {
        return Ok(());
    }
    match stream.write_all(&state.write_buf).await {
        Ok(()) => {
            let n = state.write_buf.len();
            state.bytes_sent += n as u64;
            state.last_write_at = Instant::now();
            state.write_buf.clear();
            state.check_backpressure();
            Ok(())
        }
        Err(e) => Err(DistTokioError::Write(e)),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use erly_erldist::{
        DFlag, DFlags, Framing, Handshake, HandshakeEvent, HandshakeIdentity, HandshakeRole,
        PeerInfo,
    };
    use erly_symbols::NodeName;

    use super::AsyncDistState;
    use crate::options::ConnectOptions;

    /// Run a sans-io initiator+acceptor handshake to completion and return the
    /// `Connection` for the initiator side. Used to build a real `AsyncDistState`
    /// without needing a live network.
    fn make_connection() -> erly_erldist::Connection {
        let local_name = NodeName::parse("initiator@127.0.0.1").expect("valid");
        let peer_name = NodeName::parse("acceptor@127.0.0.1").expect("valid");
        let cookie = "test_cookie";

        let (initiator_hs, init_bytes) = Handshake::initiate(
            HandshakeIdentity::new(
                local_name.clone(),
                1,
                HandshakeRole::Initiator,
                DFlags::default(),
            ),
            peer_name.clone(),
            cookie,
            0,
            Framing::Packet4,
        );
        let acceptor_hs = Handshake::accept(
            HandshakeIdentity::new(peer_name, 2, HandshakeRole::Acceptor, DFlags::default()),
            cookie,
            Framing::Packet4,
        );

        let mut to_acceptor: Vec<u8> = init_bytes;
        let mut to_initiator: Vec<u8> = Vec::new();
        let mut init_conn: Option<erly_erldist::Connection> = None;

        let mut opt_initiator = Some(initiator_hs);
        let mut opt_acceptor = Some(acceptor_hs);

        for _ in 0..100 {
            if let (true, Some(ref mut hs)) = (!to_acceptor.is_empty(), opt_acceptor.as_mut()) {
                let events = hs.feed_bytes(&to_acceptor);
                to_acceptor.clear();
                let mut done = false;
                for ev in events {
                    match ev {
                        HandshakeEvent::WriteBytes(b) => to_initiator.extend(b),
                        HandshakeEvent::HandshakeComplete { .. } => done = true,
                        _ => {}
                    }
                }
                if done {
                    opt_acceptor.take();
                }
            }
            if let (true, Some(ref mut hs)) = (!to_initiator.is_empty(), opt_initiator.as_mut()) {
                let events = hs.feed_bytes(&to_initiator);
                to_initiator.clear();
                let mut done = false;
                for ev in events {
                    match ev {
                        HandshakeEvent::WriteBytes(b) => to_acceptor.extend(b),
                        HandshakeEvent::HandshakeComplete { .. } => done = true,
                        _ => {}
                    }
                }
                if done {
                    let hs = opt_initiator.take().unwrap();
                    let (c, _) = hs
                        .into_connection_with_remainder()
                        .expect("initiator handshake complete");
                    init_conn = Some(c);
                }
            }
            if init_conn.is_some() {
                break;
            }
        }

        init_conn.expect("initiator connection not built")
    }

    fn make_state_with_flags(negotiated_flags: DFlags) -> AsyncDistState {
        let conn = make_connection();
        let peer_info = PeerInfo {
            name: NodeName::parse("acceptor@127.0.0.1").expect("valid"),
            creation: 2,
        };
        let options = ConnectOptions {
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            ..Default::default()
        };
        let mut state = AsyncDistState::new(
            conn,
            peer_info,
            negotiated_flags,
            &options,
            Instant::now(),
            NodeName::parse("initiator@127.0.0.1").expect("valid"),
            1,
        );
        // Wind the write timestamp back so the tick interval fires immediately
        // in each test (tests adjust as needed).
        let past = Instant::now() - state.tick_interval - Duration::from_millis(1);
        state.last_write_at = past;
        state
    }

    /// `should_send_tick` returns false when the write buffer has pending bytes
    /// and the peer is a published (visible) peer, even when the tick interval
    /// has elapsed.
    ///
    /// OTP `need_to_tick/4` clause 1/2: pending data on the wire means the peer
    /// is already receiving; a redundant tick would be noise.
    ///
    /// Fail-when-reverted: remove the `write_buf.is_empty()` guard in
    /// `should_send_tick` and the assertion fires.
    #[test]
    fn should_send_tick_suppressed_when_write_buf_has_pending() {
        // Published peer: DFlags::default() does NOT include Published per
        // the project convention; use an explicit set.
        let flags = DFlags::default().set(DFlag::Published);
        let mut state = make_state_with_flags(flags);

        assert!(
            state.write_buf.is_empty(),
            "precondition: write buffer must be empty"
        );
        assert!(
            state.should_send_tick(),
            "should_send_tick must return true on idle published peer after interval"
        );

        // Simulate pending user data in the write buffer.
        state.write_buf.push(0xff);
        assert!(
            !state.should_send_tick(),
            "should_send_tick must return false for published peer with pending write data"
        );
    }

    /// `should_send_tick` returns true for a hidden peer when nothing has been
    /// read since the last tick, even if the write buffer has pending bytes.
    ///
    /// OTP `need_to_tick/4` clause 3: a hidden node only generates ticks when
    /// it receives one from its peer, so we must drive it even during active
    /// writes or the hidden peer will declare us dead before the writes complete.
    ///
    /// Fail-when-reverted: remove the `peer_is_hidden() &&
    /// bytes_received == bytes_received_at_last_tick` arm in `should_send_tick`
    /// and the assertion fires.
    #[test]
    fn should_send_tick_true_for_hidden_peer_with_no_read_even_with_pending_write() {
        // Hidden peer: DFlags::default() has Published NOT set.
        let flags = DFlags::default().clear(DFlag::Published);
        let mut state = make_state_with_flags(flags);

        assert!(
            state.peer_is_hidden(),
            "precondition: peer must be hidden (Published not set)"
        );
        // Simulate pending write data.
        state.write_buf.push(0xff);
        // bytes_received == bytes_received_at_last_tick == 0: nothing read yet.
        assert_eq!(
            state.bytes_received, state.bytes_received_at_last_tick,
            "precondition: no bytes read since last tick"
        );
        assert!(
            state.should_send_tick(),
            "should_send_tick must return true for hidden peer with pending write \
             and no reads since last tick"
        );

        // Simulate a read arriving: now bytes_received advances past the snapshot.
        state.bytes_received += 64;
        assert!(
            !state.should_send_tick(),
            "should_send_tick must return false for hidden peer once data has been read"
        );
    }

    /// `should_send_tick` returns true for an idle published peer after the
    /// tick interval elapses with an empty write buffer.
    ///
    /// OTP `need_to_tick/4` clause 1/2: no writes and empty send queue ->
    /// send a tick so the peer knows we are alive.
    ///
    /// Fail-when-reverted: set `last_write_at` to `Instant::now()` (interval
    /// not elapsed) and the timer guard returns false.
    #[test]
    fn should_send_tick_true_for_idle_published_peer() {
        let flags = DFlags::default().set(DFlag::Published);
        let state = make_state_with_flags(flags);

        assert!(
            state.write_buf.is_empty(),
            "precondition: write buffer must be empty"
        );
        assert!(
            state.should_send_tick(),
            "should_send_tick must return true for idle published peer after interval elapsed"
        );
    }
}
