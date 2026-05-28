//! Async `TlsDistConnection` -- post-handshake tokio distribution connection
//! over TLS.
//!
//! Owns a `tokio-rustls` TLS stream (either client-side or server-side) and
//! drives the sans-io `Connection` state machine via async reads and writes.
//! Implements `erly_erldist::AsyncAdapter`.
//!
//! Reference: `lib/kernel/src/dist_util.erl` `con_loop`.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::BytesMut;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time;
use tokio_rustls::TlsStream;

use erly_erldist::{
    AsyncAdapter, AtomCacheStats, Connection, DFlags, DistError, DistEvent, DistMessage,
    NodeDownReason, PeerInfo, TrafficObserver,
};
use erly_erldist_tokio::{DistConnectionEvent, DistConnectionStats};
use erly_symbols::NodeName;

use crate::error::TlsDistTokioError;

const LIFECYCLE_QUEUE_CAPACITY: usize = 4096;

// ---------------------------------------------------------------------------
// TlsDistState -- post-handshake state (mirrors erly-erldist-tokio's AsyncDistState)
// ---------------------------------------------------------------------------

/// Post-handshake state for the tokio TLS distribution adapter.
///
/// Mirrors `erly_erldist_tokio::transport::AsyncDistState` in content and
/// semantics; duplicated here because `AsyncDistState` is `pub(crate)` in
/// `erly-erldist-tokio`. The TLS adapter drives the same codec and lifecycle
/// logic over `TlsStream<TcpStream>` instead of raw `TcpStream`.
pub(crate) struct TlsDistState {
    connection: Option<Connection>,
    pub(crate) peer_info: PeerInfo,
    pub(crate) negotiated_flags: DFlags,
    pub(crate) net_ticktime: Duration,
    pub(crate) tick_interval: Duration,
    max_pending_writes_bytes: usize,
    backpressure_warn_pct: u8,
    backpressure_recover_pct: u8,
    pub(crate) last_write_at: Instant,
    pub(crate) last_read_at: Instant,
    pub(crate) event_queue: VecDeque<DistEvent>,
    lifecycle_queue: VecDeque<DistConnectionEvent>,
    pub(crate) closed_signaled: bool,
    pub(crate) bytes_sent: u64,
    pub(crate) bytes_received: u64,
    pub(crate) messages_sent: u64,
    pub(crate) messages_received: u64,
    pub(crate) ticks_sent: u64,
    pub(crate) ticks_received: u64,
    last_event_at: Option<Instant>,
    connected_at: Instant,
    backpressure_warned: bool,
    local_node_name: NodeName,
    local_creation: u32,
    pub(crate) write_buf: Vec<u8>,
}

impl TlsDistState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        connection: Connection,
        peer_info: PeerInfo,
        negotiated_flags: DFlags,
        net_ticktime: Duration,
        tick_interval: Duration,
        max_pending_writes_bytes: usize,
        backpressure_warn_pct: u8,
        backpressure_recover_pct: u8,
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
            net_ticktime,
            tick_interval,
            max_pending_writes_bytes,
            backpressure_warn_pct,
            backpressure_recover_pct,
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

    pub(crate) fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>) {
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

    pub(crate) fn enqueue_message(&mut self, msg: DistMessage) -> Result<(), TlsDistTokioError> {
        if self.closed_signaled {
            return Err(TlsDistTokioError::Closed);
        }
        let conn = self.connection.as_mut().ok_or(TlsDistTokioError::Closed)?;

        let encoded = conn.send(msg).map_err(TlsDistTokioError::EncodeOnSend)?;

        let new_len = self.write_buf.len() + encoded.len();
        if new_len > self.max_pending_writes_bytes {
            return Err(TlsDistTokioError::WriteBufferFull {
                pending_bytes: new_len,
            });
        }

        self.write_buf.extend_from_slice(&encoded);
        self.check_backpressure();
        self.messages_sent += 1;
        Ok(())
    }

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

    pub(crate) fn signal_closed(
        &mut self,
        reason: NodeDownReason,
        mut events: Vec<DistEvent>,
    ) -> Vec<DistEvent> {
        if !self.closed_signaled {
            self.closed_signaled = true;
            self.push_lifecycle(DistConnectionEvent::PeerClosed { reason });
            self.push_lifecycle(DistConnectionEvent::Closed);
            events.push(DistEvent::Closed { reason });
        }
        events
    }

    pub(crate) fn signal_bad_frame(&mut self, source: DistError) -> TlsDistTokioError {
        self.signal_closed(NodeDownReason::ConnectionClosed, vec![]);
        TlsDistTokioError::DecodeAfterHandshake(source)
    }

    pub(crate) fn is_peer_not_responding(&self) -> bool {
        self.last_read_at.elapsed() > self.net_ticktime
    }

    pub(crate) fn should_send_tick(&self) -> bool {
        self.last_write_at.elapsed() >= self.tick_interval
    }

    pub(crate) fn enqueue_tick(&mut self) -> Result<(), TlsDistTokioError> {
        let conn = self.connection.as_mut().ok_or(TlsDistTokioError::Closed)?;
        let tick_bytes = conn.send_tick();
        let new_len = self.write_buf.len() + tick_bytes.len();
        if new_len > self.max_pending_writes_bytes {
            return Err(TlsDistTokioError::WriteBufferFull {
                pending_bytes: new_len,
            });
        }
        self.write_buf.extend_from_slice(&tick_bytes);
        self.last_write_at = Instant::now();
        self.ticks_sent += 1;
        self.push_lifecycle(DistConnectionEvent::TickSent);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// TlsDistConnectionStats
// ---------------------------------------------------------------------------

/// Cumulative statistics for a [`TlsDistConnection`].
#[derive(Debug, Clone)]
pub struct TlsDistConnectionStats {
    /// Shared connection counters.
    pub inner: DistConnectionStats,
    /// Negotiated TLS protocol version.
    pub tls_version: rustls::ProtocolVersion,
    /// Negotiated cipher suite.
    pub cipher_suite: rustls::SupportedCipherSuite,
}

impl From<&TlsDistConnectionStats> for DistConnectionStats {
    fn from(s: &TlsDistConnectionStats) -> Self {
        s.inner.clone()
    }
}

// ---------------------------------------------------------------------------
// TlsDistConnection
// ---------------------------------------------------------------------------

/// A fully-established async Erlang distribution connection over TLS.
///
/// Owns a `tokio-rustls` TLS stream and drives the sans-io `Connection`
/// state machine from `erly-erldist`. Implements
/// `erly_erldist::AsyncAdapter`.
///
/// `TlsDistConnection` is `Send`. It does **not** implement `Sync`; wrap
/// with `tokio::sync::Mutex` for multi-task sharing.
///
/// Cancellation safety: `poll().await` is NOT cancellation-safe in the
/// strong sense (partial reads may be lost if the future is dropped mid-read).
/// Drive from a dedicated task.
pub struct TlsDistConnection {
    /// The TLS stream. `Option` for ownership on close/drop.
    /// Invariant: `Some` for the entire live lifetime.
    pub(crate) tls_stream: Option<TlsStream<TcpStream>>,
    pub(crate) state: TlsDistState,
    /// TLS-specific snapshot fields captured once at construction.
    pub(crate) tls_version: rustls::ProtocolVersion,
    pub(crate) cipher_suite: rustls::SupportedCipherSuite,
}

impl fmt::Debug for TlsDistConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsDistConnection")
            .field("peer_info", &self.state.peer_info)
            .field("tls_version", &self.tls_version)
            .field("write_buf_len", &self.state.write_buf.len())
            .field("closed_signaled", &self.state.closed_signaled)
            .finish_non_exhaustive()
    }
}

impl TlsDistConnection {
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

    /// Atom-cache statistics for this connection.
    pub fn atom_cache_stats(&self) -> Option<AtomCacheStats> {
        self.state.atom_cache_stats()
    }

    /// This node's name as established by the handshake.
    pub fn local_node_name(&self) -> &NodeName {
        self.state.local_node_name()
    }

    /// This node's creation as established by the handshake.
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
    /// certificate). `None` in two cases:
    ///
    /// - The connection was established in `TlsClientMode::Insecure` or
    ///   `TlsServerMode::Insecure` and the peer sent no certificate.
    /// - The connection has been closed (the stream has been taken on drop).
    ///
    /// OTP equivalent: `ssl:peercert/1`. rustls retains the negotiated peer
    /// certificate chain for the connection's lifetime via
    /// `CommonState::peer_certificates()`, accessible through the inner
    /// rustls `Connection` at `get_ref().1`.
    pub fn peer_certificate(&self) -> Option<&rustls::pki_types::CertificateDer<'static>> {
        let stream = self.tls_stream.as_ref()?;
        let certs = match stream {
            TlsStream::Client(s) => s.get_ref().1.peer_certificates(),
            TlsStream::Server(s) => s.get_ref().1.peer_certificates(),
        }?;
        certs.first()
    }

    /// Register a [`TrafficObserver`] to observe every frame this connection
    /// decodes or encodes.
    pub fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>) {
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

    /// Drain and return all queued lifecycle events.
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

    /// Check that the connection is still alive by sending a tick frame.
    ///
    /// Enqueues a tick and flushes the write buffer to the TLS stream.
    /// A live connection accepts the write without error; a dead or
    /// half-closed connection surfaces a write error.
    ///
    /// This method does NOT read inbound data and therefore does NOT
    /// consume or discard application messages (monitor DOWN, RPC
    /// replies, gen_server calls, etc.) that the peer may have
    /// pipelined.  Those messages remain available from the next
    /// [`AsyncAdapter::poll`] call.
    ///
    /// OTP's `net_tick` mechanism (`dist_util.erl:con_loop`) works the
    /// same way: ticks are sent unconditionally on the write path; the
    /// read path (driven by the `poll` loop) is the only place where
    /// inbound tick replies and the net_ticktime deadline are checked.
    /// Merging both into a single method that then discards inbound
    /// application frames is not OTP-faithful.
    pub async fn health_check(&mut self) -> Result<(), TlsDistTokioError> {
        if self.state.closed_signaled {
            return Err(TlsDistTokioError::Closed);
        }
        self.state.enqueue_tick()?;
        let stream = self.tls_stream.as_mut().ok_or(TlsDistTokioError::Closed)?;
        flush_tls_write_buf(stream, &mut self.state).await
    }

    /// Flush pending writes and close the TLS connection gracefully.
    pub async fn close(mut self) -> Result<(), TlsDistTokioError> {
        self.close_in_place().await
    }

    async fn close_in_place(&mut self) -> Result<(), TlsDistTokioError> {
        let stream = match self.tls_stream.as_mut() {
            Some(s) => s,
            None => return Ok(()),
        };

        if !self.state.write_buf.is_empty() {
            let _ = flush_tls_write_buf(stream, &mut self.state).await;
        }

        let _ = stream.shutdown().await;
        self.tls_stream.take();
        Ok(())
    }
}

impl Drop for TlsDistConnection {
    fn drop(&mut self) {
        // Synchronous drop: just take the stream and let the OS close it.
        // Consumers that want a clean close should call `.close().await`.
        self.tls_stream.take();
    }
}

// ---------------------------------------------------------------------------
// AsyncAdapter impl
// ---------------------------------------------------------------------------

impl AsyncAdapter for TlsDistConnection {
    type Error = TlsDistTokioError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistTokioError> {
        if self.state.closed_signaled {
            return Err(TlsDistTokioError::Closed);
        }
        self.state.enqueue_message(msg)?;

        let stream = self.tls_stream.as_mut().ok_or(TlsDistTokioError::Closed)?;
        flush_tls_write_buf(stream, &mut self.state).await
    }

    /// Receive available events, waiting until at least one arrives.
    ///
    /// Drives the connection loop: sends pending ticks, reads inbound bytes,
    /// feeds the codec, and returns any decoded events.
    async fn poll(&mut self) -> Result<Vec<DistEvent>, TlsDistTokioError> {
        if self.state.closed_signaled {
            return Err(TlsDistTokioError::Closed);
        }

        if !self.state.event_queue.is_empty() {
            return Ok(self.state.event_queue.drain(..).collect());
        }

        let stream = self.tls_stream.as_mut().ok_or(TlsDistTokioError::Closed)?;

        if self.state.is_peer_not_responding() {
            let events = self
                .state
                .signal_closed(NodeDownReason::NetTickTimeout, vec![]);
            return Ok(events);
        }

        if self.state.should_send_tick() {
            self.state.enqueue_tick()?;
        }

        if !self.state.write_buf.is_empty() {
            flush_tls_write_buf(stream, &mut self.state).await?;
        }

        let read_timeout = self.state.tick_interval;
        let mut buf = BytesMut::with_capacity(4096);

        let n = match time::timeout(read_timeout, stream.read_buf(&mut buf)).await {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(TlsDistTokioError::Read(e)),
            Err(_elapsed) => {
                return Ok(vec![]);
            }
        };

        if n == 0 {
            let events = self
                .state
                .signal_closed(NodeDownReason::ConnectionClosed, vec![]);
            return Ok(events);
        }

        let raw_events = self.state.feed_bytes(&buf[..n]);

        let mut out = Vec::with_capacity(raw_events.len());
        for event in raw_events {
            match event {
                DistEvent::BadFrame { source } => {
                    return Err(self.state.signal_bad_frame(source));
                }
                DistEvent::Tick => {
                    self.state.ticks_received += 1;
                    self.state.push_lifecycle(DistConnectionEvent::TickReceived);
                    // Ticks are not surfaced to the consumer.
                }
                other => {
                    if matches!(other, DistEvent::Closed { .. }) {
                        self.state.closed_signaled = true;
                    } else {
                        self.state.messages_received += 1;
                    }
                    out.push(other);
                }
            }
        }

        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// I/O helpers
// ---------------------------------------------------------------------------

/// Flush the state's write buffer to the TLS stream.
pub(crate) async fn flush_tls_write_buf(
    stream: &mut TlsStream<TcpStream>,
    state: &mut TlsDistState,
) -> Result<(), TlsDistTokioError> {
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
        Err(e) => Err(TlsDistTokioError::Write(e)),
    }
}
