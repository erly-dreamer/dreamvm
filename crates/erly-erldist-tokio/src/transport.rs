//! Async I/O helpers for the tokio distribution adapter.
//!
//! Provides `AsyncTransport`, an abstraction over `tokio::net::TcpStream`
//! for the send/receive loop. Plain TCP only; TLS lives in a sibling crate.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use erly_erldist::{
    AtomCacheStats, Connection, DFlags, DistError, DistEvent, DistMessage, NodeDownReason,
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

    /// Check if a tick should be sent.
    pub(crate) fn should_send_tick(&self) -> bool {
        self.last_write_at.elapsed() >= self.tick_interval
    }

    /// Encode a tick frame and queue it.
    pub(crate) fn enqueue_tick(&mut self) -> Result<(), DistTokioError> {
        let conn = self.connection.as_mut().ok_or(DistTokioError::Closed)?;
        let tick_bytes = conn.send_tick();
        self.write_buf.extend_from_slice(&tick_bytes);
        self.last_write_at = Instant::now();
        self.ticks_sent += 1;
        self.push_lifecycle(DistConnectionEvent::TickSent);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Async I/O helpers for TcpStream
// ---------------------------------------------------------------------------

/// Try to flush the state's write buffer to the stream.
///
/// Best-effort: does not loop. Flushes what the OS accepts and leaves the
/// rest for the next call.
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
