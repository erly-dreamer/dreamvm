//! Async `TlsDistConnection`: post-handshake tokio distribution connection
//! over TLS.
//!
//! Owns a `tokio-rustls` TLS stream (either client-side or server-side) and
//! drives the sans-io `Connection` state machine via async reads and writes.
//! Implements `crate::AsyncAdapter`.
//!
//! Generic over the underlying stream type `S` (default
//! `tokio::net::TcpStream`): the TLS stream is `TlsStream<S>`. Callers that
//! want a non-TCP base stream (an in-memory duplex pipe for tests, a custom
//! transport) can substitute `S`; the same I/O driver works for all of
//! them.
//!
//! Reference: `lib/kernel/src/dist_util.erl` `con_loop`.

use std::collections::VecDeque;
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use ::tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use ::tokio::net::TcpStream;
use ::tokio::time;
use bytes::{Buf, BytesMut};
use tokio_rustls::TlsStream;

use crate::tokio::{DistConnectionEvent, DistConnectionStats};
use crate::{
    AsyncAdapter, AtomCacheStats, Connection, DFlags, DistError, DistEvent, DistMessage,
    EnqueueError, NodeDownReason, PeerInfo, PreparedDistFrame, PreparedDistSend,
    PreparedDistSendFailure, PreparedDistSpawnReply, PreparedDistSpawnReplyFailure,
    PreparedDistSpawnRequest, PreparedDistSpawnRequestFailure, PreparedFrameAdmissionFailure,
    PreparedFrameAdmissionFailureKind, PreparedFrameCommitFailure, TrafficObserver,
};
use erly_symbols::NodeName;

use crate::tokio::tls::error::TlsDistTokioError;

const LIFECYCLE_QUEUE_CAPACITY: usize = 4096;

// ---------------------------------------------------------------------------
// TlsDistState -- post-handshake state (mirrors the plaintext tokio AsyncDistState)
// ---------------------------------------------------------------------------

/// Post-handshake state for the tokio TLS distribution adapter.
///
/// Mirrors `crate::tokio::transport::AsyncDistState` in content and
/// semantics; duplicated here because `AsyncDistState` is `pub(crate)` in
/// [`crate::tokio`]. The TLS adapter drives the same codec and lifecycle
/// logic over `TlsStream<TcpStream>` instead of raw `TcpStream`.
pub(crate) struct TlsDistState {
    connection: Option<Connection>,
    pub(crate) peer_info: PeerInfo,
    pub(crate) negotiated_flags: DFlags,
    pub(crate) net_ticktime: Duration,
    /// Divisor retained across live ticktime changes.
    pub(crate) tick_intensity: u32,
    pub(crate) tick_interval: Duration,
    max_pending_writes_bytes: usize,
    backpressure_warn_pct: u8,
    backpressure_recover_pct: u8,
    pub(crate) last_write_at: Instant,
    pub(crate) last_read_at: Instant,
    /// Deadline at which a silent peer becomes not responding.
    ///
    /// Kept separately from `last_read_at` so a live ticktime change can
    /// preserve the fraction of the existing deadline already consumed.
    pub(crate) not_responding_at: Instant,
    pub(crate) event_queue: VecDeque<DistEvent>,
    lifecycle_queue: VecDeque<DistConnectionEvent>,
    pub(crate) closed_signaled: bool,
    pub(crate) bytes_sent: u64,
    pub(crate) bytes_received: u64,
    pub(crate) messages_sent: u64,
    pub(crate) messages_received: u64,
    pub(crate) ticks_sent: u64,
    pub(crate) ticks_received: u64,
    /// `bytes_received` as of the last tick we sent. OTP's `send_tick`
    /// compares the OS-level read count against its previous value
    /// (`RDiff = R - Read`, `dist_util.erl:1200`) to decide whether anything
    /// arrived from the peer since; `need_to_tick`'s hidden-peer clause keys
    /// off `RDiff == 0`.
    pub(crate) bytes_received_at_last_tick: u64,
    last_event_at: Option<Instant>,
    connected_at: Instant,
    backpressure_warned: bool,
    local_node_name: NodeName,
    local_creation: u32,
    /// Plaintext queued for rustls.
    ///
    /// `BytesMut::advance` consumes plaintext accepted by rustls without
    /// shifting the remaining plaintext after every partial write.
    pub(crate) write_buf: BytesMut,
    /// One admitted preencoded frame at the FIFO head.
    prepared_write: Option<PreparedDistFrame>,
    read_buf: BytesMut,
}

impl TlsDistState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        connection: Connection,
        peer_info: PeerInfo,
        negotiated_flags: DFlags,
        net_ticktime: Duration,
        tick_intensity: u32,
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
            tick_intensity,
            tick_interval,
            max_pending_writes_bytes,
            backpressure_warn_pct,
            backpressure_recover_pct,
            last_write_at: now,
            last_read_at: now,
            not_responding_at: crate::tokio::options::saturating_deadline(now, net_ticktime),
            event_queue: VecDeque::new(),
            lifecycle_queue,
            closed_signaled: false,
            bytes_sent: 0,
            bytes_received: 0,
            messages_sent: 0,
            messages_received: 0,
            ticks_sent: 0,
            ticks_received: 0,
            bytes_received_at_last_tick: 0,
            last_event_at: None,
            connected_at: now,
            backpressure_warned: false,
            local_node_name,
            local_creation,
            write_buf: BytesMut::new(),
            prepared_write: None,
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
        self.pending_write_bytes()
    }

    fn pending_write_bytes(&self) -> usize {
        self.prepared_write
            .as_ref()
            .map_or(0, PreparedDistFrame::remaining_len)
            + self.write_buf.len()
    }

    fn has_pending_writes(&self) -> bool {
        self.prepared_write.is_some() || !self.write_buf.is_empty()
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
            current_pending_write_bytes: self.pending_write_bytes(),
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
        let len = self.pending_write_bytes();
        let warn_threshold = scale_backpressure_pct(cap, self.backpressure_warn_pct);
        let recover_threshold = scale_backpressure_pct(cap, self.backpressure_recover_pct);

        if !self.backpressure_warned && len > warn_threshold {
            self.push_lifecycle(DistConnectionEvent::BackpressureWarning {
                pending_bytes: len,
                threshold: warn_threshold,
            });
            self.backpressure_warned = true;
        } else if self.backpressure_warned && (len < recover_threshold || len == 0) {
            self.push_lifecycle(DistConnectionEvent::BackpressureRecovered);
            self.backpressure_warned = false;
        }
    }

    pub(crate) fn enqueue_message(&mut self, msg: DistMessage) -> Result<(), TlsDistTokioError> {
        if self.closed_signaled {
            return Err(TlsDistTokioError::Closed);
        }
        // Decide the watermark BEFORE handing the message to the codec.
        // `Connection::send` advances the outbound atom cache as it encodes,
        // so refusing after that point would leave our cache claiming the
        // peer has seen atoms whose frame we then dropped -- a divergence the
        // peer can never recover from. Comparing the already-queued length
        // against the limit (rather than the post-append length) also mirrors
        // OTP, whose `+zdbbl` check is `qsize >= erts_dist_buf_busy_limit`
        // in `erts/emulator/beam/dist.c`; the buffer may overshoot by at most
        // one message.
        let pending_bytes = self.pending_write_bytes();
        if self.prepared_write.is_some() {
            return Err(TlsDistTokioError::WriteBufferFull { pending_bytes });
        }
        if pending_bytes >= self.max_pending_writes_bytes {
            return Err(TlsDistTokioError::WriteBufferFull { pending_bytes });
        }

        let conn = self.connection.as_mut().ok_or(TlsDistTokioError::Closed)?;
        let encoded = conn.send(msg).map_err(TlsDistTokioError::EncodeOnSend)?;
        self.write_buf.extend_from_slice(&encoded);
        self.check_backpressure();
        self.messages_sent += 1;
        Ok(())
    }

    #[allow(clippy::result_large_err)] // Exact frame return must not allocate on refusal.
    fn preflight_prepared_frame(
        &self,
        frame: &PreparedDistFrame,
    ) -> Result<(), PreparedFrameAdmissionFailureKind> {
        if self.closed_signaled {
            return Err(PreparedFrameAdmissionFailureKind::Closed);
        }
        let Some(connection) = self.connection.as_ref() else {
            return Err(PreparedFrameAdmissionFailureKind::Closed);
        };
        if !connection.owns_prepared_frame(frame) {
            return Err(PreparedFrameAdmissionFailureKind::ForeignConnection);
        }
        let pending_bytes = self.pending_write_bytes();
        if pending_bytes != 0 {
            return Err(PreparedFrameAdmissionFailureKind::QueueBusy { pending_bytes });
        }
        Ok(())
    }

    fn prepared_send_term_budget(
        &self,
        from: &erly_symbols::Pid,
        target: &crate::PreparedDistSendTarget,
    ) -> Result<usize, crate::PreparedDistSendFailureKind> {
        let connection = self
            .connection
            .as_ref()
            .ok_or(crate::PreparedDistSendFailureKind::ConnectionClosed)?;
        connection.prepared_send_term_budget(from, target)
    }

    #[allow(clippy::too_many_arguments)] // The fields are the op-29 wire tuple.
    fn prepared_spawn_request_term_budget(
        &self,
        request_id: &erly_symbols::Ref,
        from: &erly_symbols::Pid,
        group_leader: &erly_symbols::Pid,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Result<usize, crate::PreparedDistSpawnRequestFailureKind> {
        let connection = self
            .connection
            .as_ref()
            .ok_or(crate::PreparedDistSpawnRequestFailureKind::ConnectionClosed)?;
        connection.prepared_spawn_request_term_budget(
            request_id,
            from,
            group_leader,
            module,
            function,
            arity,
        )
    }

    fn prepared_spawn_reply_term_budget(
        &self,
        reply: &crate::PreparedDistSpawnReply,
    ) -> Result<usize, crate::PreparedDistSpawnReplyFailureKind> {
        let connection = self
            .connection
            .as_ref()
            .ok_or(crate::PreparedDistSpawnReplyFailureKind::ConnectionClosed)?;
        connection.prepared_spawn_reply_term_budget(reply)
    }

    fn install_prepared_frame(&mut self, frame: PreparedDistFrame) {
        self.prepared_write = Some(frame);
        self.messages_sent += 1;
        self.check_backpressure();
        let connection = self
            .connection
            .as_ref()
            .expect("prepared-frame preflight retained the live connection");
        let frame = self
            .prepared_write
            .as_ref()
            .expect("prepared frame was installed before observation");
        connection.observe_prepared_outbound(frame);
    }

    #[allow(clippy::result_large_err)] // Exact frame return must not allocate on refusal.
    fn admit_prepared_frame(
        &mut self,
        frame: PreparedDistFrame,
    ) -> Result<(), PreparedFrameAdmissionFailure> {
        if let Err(kind) = self.preflight_prepared_frame(&frame) {
            return Err(PreparedFrameAdmissionFailure::new(kind, frame));
        }
        self.install_prepared_frame(frame);
        Ok(())
    }

    pub(crate) fn feed_bytes(&mut self, data: &[u8]) -> Vec<DistEvent> {
        let conn = match self.connection.as_mut() {
            Some(c) => c,
            None => return vec![],
        };
        self.bytes_received += data.len() as u64;
        self.last_read_at = Instant::now();
        self.not_responding_at =
            crate::tokio::options::saturating_deadline(self.last_read_at, self.net_ticktime);
        self.last_event_at = Some(self.last_read_at);
        conn.feed_bytes(data)
    }

    /// Feed the first `n` bytes of [`Self::read_buf`] into the codec.
    ///
    /// Exists so the read path never has to split a prefix off the buffer.
    /// `BytesMut::split_to` advances the buffer's window rather than rewinding
    /// it, and `clear` only resets the length -- so a `clear` / read /
    /// `split_to(n)` cycle loses `n` bytes of spare capacity per read. The
    /// scratch walks down to nothing and the reads degenerate to a byte or two
    /// before `BytesMut` reclaims the allocation. Harmless at one read per
    /// poll; ruinous now that [`Self::poll`] drains a bulk transfer in a single
    /// call, where the walk completes within one message.
    ///
    /// Taking the buffer out for the call is what lets the codec borrow
    /// `&mut self` while the bytes are borrowed; `BytesMut` is three words, so
    /// the move is free and no allocation is involved. Mirrors
    /// `AsyncDistState::feed_read_buf` in the plaintext sibling.
    pub(crate) fn feed_read_buf(&mut self, n: usize) -> Vec<DistEvent> {
        let buf = std::mem::take(&mut self.read_buf);
        let events = self.feed_bytes(&buf[..n]);
        self.read_buf = buf;
        events
    }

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

    pub(crate) fn signal_bad_frame(&mut self, source: DistError) -> TlsDistTokioError {
        self.signal_closed(NodeDownReason::ConnectionClosed, vec![]);
        TlsDistTokioError::DecodeAfterHandshake(source)
    }

    /// Drain `event_queue`, counting ticks and emitting `TickReceived`
    /// lifecycle events for each. Returns the caller-visible events.
    ///
    /// Used by `poll` so that ticks arriving via the remainder path (pipelined
    /// bytes after the final handshake frame, pushed into `event_queue` by
    /// `build_tls_connection`) are counted even when the early-return branch
    /// is taken before any read happens.
    pub(crate) fn drain_event_queue_counted(&mut self) -> Vec<DistEvent> {
        let raw: Vec<DistEvent> = self.event_queue.drain(..).collect();
        let mut out = Vec::with_capacity(raw.len());
        for event in raw {
            match event {
                DistEvent::Tick => {
                    self.ticks_received += 1;
                    self.push_lifecycle(DistConnectionEvent::TickReceived);
                    // Ticks are not surfaced to the caller.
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

    pub(crate) fn is_peer_not_responding(&self) -> bool {
        Instant::now() > self.not_responding_at
    }

    /// Change the net tick time on a live TLS connection.
    ///
    /// Preserves `tick_intensity`, recomputes the periodic cadence, and
    /// rescales the outstanding dead-peer deadline so shortening cannot
    /// declare a quiet connection dead immediately. The caller owns OTP's
    /// fleet-level transition protocol and rounding.
    pub(crate) fn set_net_ticktime(
        &mut self,
        net_ticktime: Duration,
    ) -> Result<(), TlsDistTokioError> {
        self.set_tick_configuration(net_ticktime, self.tick_intensity)
    }

    /// Apply the coordinator's admitted tick configuration between polls.
    pub(crate) fn set_tick_configuration(
        &mut self,
        net_ticktime: Duration,
        tick_intensity: u32,
    ) -> Result<(), TlsDistTokioError> {
        if !(4..=1000).contains(&tick_intensity) {
            return Err(TlsDistTokioError::InvalidConfig {
                reason: "tick_intensity must be in the range 4..=1000 per dist_util.erl",
            });
        }
        let tick_interval = net_ticktime / tick_intensity;
        if tick_interval < Duration::from_millis(1) {
            return Err(TlsDistTokioError::InvalidConfig {
                reason: "net_ticktime / tick_intensity must be at least 1ms; \
                         increase net_ticktime or decrease tick_intensity",
            });
        }

        let now = Instant::now();
        if !crate::tokio::options::is_representable_deadline(now, net_ticktime) {
            return Err(TlsDistTokioError::InvalidConfig {
                reason: "net_ticktime is too large to represent as a deadline instant",
            });
        }
        let remaining = self.not_responding_at.saturating_duration_since(now);
        let rescaled = rescale(remaining, self.net_ticktime, net_ticktime);
        let Some(not_responding_at) = now.checked_add(rescaled) else {
            return Err(TlsDistTokioError::InvalidConfig {
                reason: "net_ticktime is too large to represent as a deadline instant",
            });
        };
        self.not_responding_at = not_responding_at;
        self.net_ticktime = net_ticktime;
        self.tick_intensity = tick_intensity;
        self.tick_interval = tick_interval;
        Ok(())
    }

    /// Whether the peer is hidden, i.e. `publish_type = hidden`.
    ///
    /// Derives from `DFLAG_PUBLISHED` the way OTP's does
    /// (`dist_util.erl:~915-921`): a peer that did not set the flag is hidden.
    pub(crate) fn peer_is_hidden(&self) -> bool {
        !self.negotiated_flags.contains(crate::DFlag::Published)
    }

    /// Whether a tick should be sent at this moment.
    ///
    /// Implements OTP `dist_util:need_to_tick/4` (`dist_util.erl:1231-1238`)
    /// in full:
    ///
    /// - Clauses 1 and 2 (`need_to_tick(_, _, 0, 0)` /
    ///   `need_to_tick(_, _, 0, false)`, lines 1231-1234): nothing written and
    ///   an empty send queue -> tick. When the send queue has bytes the peer is
    ///   already receiving data from us and a tick would be redundant.
    /// - Clause 3 (`need_to_tick(hidden, 0, _, _) -> true`, line 1235): a
    ///   hidden peer we have read nothing from since the last tick gets one
    ///   *regardless* of the send queue. A hidden node only generates ticks
    ///   when it receives one, so skipping the tick while our writes are in
    ///   flight risks it declaring us dead before they land.
    pub(crate) fn should_send_tick(&self) -> bool {
        self.next_tick_deadline()
            .is_some_and(|deadline| deadline <= Instant::now())
    }

    /// Original periodic deadline when current traffic permits a tick.
    pub(crate) fn next_tick_deadline(&self) -> Option<Instant> {
        if self.closed_signaled {
            return None;
        }
        self.connection.as_ref()?;
        // OTP's first clauses permit a tick on an empty output queue. Its
        // hidden-peer clause permits it with queued output only while no new
        // bytes have arrived since the previous tick.
        if self.has_pending_writes()
            && !(self.peer_is_hidden() && self.bytes_received == self.bytes_received_at_last_tick)
        {
            return None;
        }
        self.last_write_at.checked_add(self.tick_interval)
    }

    /// Encode a tick frame and queue it.
    ///
    /// **No watermark here.** The check used to live in this function and was
    /// safe only because [`Self::should_send_tick`] required an empty write
    /// buffer, so the periodic path could never reach it. Now that
    /// `should_send_tick` implements OTP's hidden-peer clause
    /// (`need_to_tick(hidden, 0, _, _) -> true`, `dist_util.erl:1235`), which
    /// ticks *with* pending writes, the periodic path reaches a non-empty
    /// buffer routinely. A watermark here would then return
    /// `Err(WriteBufferFull)` out of `poll_inner`'s `enqueue_tick()?` --
    /// before the flush that would have drained the buffer, and discarding
    /// the inbound events that call was about to deliver. That is a permanent
    /// wedge, not a transient error.
    ///
    /// The check therefore lives at the `health_check` call site, which is the
    /// only caller that ticks on demand regardless of queued data and has no
    /// OTP analogue. This mirrors the plaintext sibling
    /// ([`crate::tokio`]), which has always placed it there for the same
    /// reason.
    ///
    /// OTP itself answers "is there room" before composing a tick rather than
    /// by refusing one, and it does not answer it the same way for every peer:
    /// `need_to_tick/4` skips the tick when the send queue is non-empty in
    /// clauses 1 and 2, and clause 3 ticks a hidden peer regardless.
    /// `send_aux_tick/2` (`dist_util.erl:1240`) splits the same way -- it
    /// returns `ok` without sending only for `publish_type = normal`.
    ///
    /// There is no atom-cache hazard in either placement:
    /// `Connection::send_tick` returns a fixed four-byte frame and never
    /// advances the outbound cache.
    pub(crate) fn enqueue_tick(&mut self) -> Result<(), TlsDistTokioError> {
        let conn = self.connection.as_mut().ok_or(TlsDistTokioError::Closed)?;
        let tick_bytes = conn.send_tick();
        self.write_buf.extend_from_slice(&tick_bytes);
        self.last_write_at = Instant::now();
        self.bytes_received_at_last_tick = self.bytes_received;
        self.ticks_sent += 1;
        self.push_lifecycle(DistConnectionEvent::TickSent);
        Ok(())
    }

    /// Queue OTP's transition auxiliary tick without touching the socket.
    ///
    /// `dist_util:send_aux_tick/2` skips a visible peer only while it already
    /// has pending output. Hidden peers always receive the auxiliary tick,
    /// including while their output queue is backpressured.
    pub(crate) fn enqueue_aux_tick(&mut self) -> Result<bool, TlsDistTokioError> {
        if !self.peer_is_hidden() && self.has_pending_writes() {
            return Ok(false);
        }
        self.enqueue_tick()?;
        Ok(true)
    }
}

/// Rescale an outstanding deadline from `old` ticktime to `new`, preserving
/// the fraction not yet consumed.
fn rescale(remaining: Duration, old: Duration, new: Duration) -> Duration {
    debug_assert!(!old.is_zero(), "net_ticktime is validated non-zero");
    let scaled = remaining
        .as_nanos()
        .checked_mul(new.as_nanos())
        .map(|product| product / old.as_nanos())
        .and_then(|nanos| u64::try_from(nanos).ok())
        .map_or(new, Duration::from_nanos);
    scaled.min(new)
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
/// Generic over the underlying stream type `S` (default
/// `tokio::net::TcpStream`): the TLS stream is `TlsStream<S>`. The default
/// `TlsDistConnection<TcpStream>` (also exported as
/// [`crate::tokio::tls::TcpTlsDistConnection`] for callers that prefer an explicit
/// name) covers the OTP `inet_tls_dist` shape -- TLS over TCP. A non-TCP
/// base stream (an in-memory duplex pipe for tests, a fault-injecting or
/// recording wrapper) is interchangeable as `S`, driven by the same I/O
/// machinery.
///
/// Owns a `tokio-rustls` TLS stream and drives the sans-io `Connection`
/// state machine from [`crate`]. Implements
/// `crate::AsyncAdapter`.
///
/// `TlsDistConnection<S>` is `Send` whenever `S: Send` (which the bound
/// already requires). It does **not** implement `Sync`; wrap with
/// `tokio::sync::Mutex` for multi-task sharing.
///
/// Cancellation safety: `poll().await` is NOT cancellation-safe in the
/// strong sense (partial reads may be lost if the future is dropped
/// mid-read). Drive from a dedicated task.
pub struct TlsDistConnection<S = TcpStream>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    /// The TLS stream. `Option` for ownership on close/drop.
    /// Invariant: `Some` for the entire live lifetime.
    pub(crate) tls_stream: Option<TlsStream<S>>,
    pub(crate) state: TlsDistState,
    /// TLS-specific snapshot fields captured once at construction.
    pub(crate) tls_version: rustls::ProtocolVersion,
    pub(crate) cipher_suite: rustls::SupportedCipherSuite,
}

impl<S> fmt::Debug for TlsDistConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsDistConnection")
            .field("peer_info", &self.state.peer_info)
            .field("tls_version", &self.tls_version)
            .field("write_buf_len", &self.state.pending_write_bytes())
            .field("closed_signaled", &self.state.closed_signaled)
            .finish_non_exhaustive()
    }
}

impl<S> TlsDistConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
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
    ///
    /// This counts the plaintext frames still waiting to be handed to rustls,
    /// NOT any TLS records rustls has already encrypted into its own send buffer
    /// but not yet pushed to the socket. [`Self::try_flush`] deliberately feeds
    /// rustls only when its send buffer has drained (see there). On a stalled
    /// peer the accumulation therefore shows up here in `write_buf`, which is
    /// exactly what a `+zdbbl`-style busy watermark needs, rather than
    /// vanishing into rustls.
    pub fn pending_write_bytes(&self) -> usize {
        self.state.write_buf_len()
    }

    /// Whether an admitted segmented frame still owns the adapter FIFO head.
    ///
    /// A caller serializing multiple operation families must keep its outer
    /// cutoff installed until this becomes false. Ordinary encoded output can
    /// then queue behind any bytes already handed to rustls.
    #[doc(hidden)]
    pub fn has_pending_prepared_write(&self) -> bool {
        self.state.prepared_write.is_some()
    }

    /// The net tick time currently in force for this connection.
    pub fn net_ticktime(&self) -> Duration {
        self.state.net_ticktime
    }

    /// The keepalive cadence, `net_ticktime / tick_intensity`.
    pub fn tick_interval(&self) -> Duration {
        self.state.tick_interval
    }

    /// The original next periodic tick deadline when current traffic permits it.
    ///
    /// `None` means the connection is closed, its output/read state suppresses
    /// a periodic tick under OTP's visible/hidden traffic rules, or the
    /// configured deadline cannot be represented by the host clock.
    /// This query neither queues a tick nor changes its phase. Drive the next
    /// poll by this deadline while retaining ordinary I/O and shutdown wakes.
    pub fn next_tick_deadline(&self) -> Option<Instant> {
        self.state.next_tick_deadline()
    }

    /// Change the net tick time on this live TLS connection.
    ///
    /// The tick intensity is preserved and the new cadence takes effect on the
    /// next poll. The outstanding dead-peer deadline is rescaled rather than
    /// reset, matching the plaintext adapter. This is the per-connection
    /// primitive beneath OTP's fleet-level `set_net_ticktime/2` transition;
    /// callers still own rounding, auxiliary ticks, and deferred shortening.
    ///
    /// # Errors
    ///
    /// Returns [`TlsDistTokioError::InvalidConfig`] when the derived interval
    /// would be under one millisecond. The connection is unchanged on error.
    pub fn set_net_ticktime(&mut self, net_ticktime: Duration) -> Result<(), TlsDistTokioError> {
        self.state.set_net_ticktime(net_ticktime)
    }

    /// Apply the owning coordinator's time and divisor between polls.
    ///
    /// Use this when the coordinator admits its initial kernel configuration
    /// after transport construction. Both values become effective together;
    /// the outstanding dead-peer deadline keeps the same consumed fraction.
    /// Subsequent [`Self::set_net_ticktime`] calls retain this divisor.
    /// This does not run OTP's fleet-level ticktime transition protocol.
    ///
    /// # Errors
    ///
    /// Returns [`TlsDistTokioError::InvalidConfig`] when the divisor is outside
    /// 4..=1000 or the derived interval is below one millisecond. No state is
    /// changed on refusal.
    pub fn set_tick_configuration(
        &mut self,
        net_ticktime: Duration,
        tick_intensity: u32,
    ) -> Result<(), TlsDistTokioError> {
        self.state
            .set_tick_configuration(net_ticktime, tick_intensity)
    }

    /// Encode and QUEUE a message for transmission WITHOUT flushing to the socket
    /// (the accumulating-producer seam, mirroring the plaintext
    /// `crate::tokio::DistConnection::enqueue`).
    ///
    /// The non-flushing half of [`AsyncAdapter::send`]: where `send` encodes then
    /// awaits a full flush of the write buffer, this only appends the encoded frame
    /// to the write buffer and returns immediately. The bytes are driven onto
    /// the TLS stream later by [`Self::try_flush`] (or the next `send` / `poll`).
    /// This lets a caller accumulate frames and drive back-pressure off
    /// [`Self::pending_write_bytes`] (a `+zdbbl` distribution-buffer busy
    /// watermark) rather than stalling one send at a time on a slow peer.
    ///
    /// Returns `Err(WriteBufferFull)` if the buffer would overflow the configured
    /// `max_pending_writes_bytes`, `Err(Closed)` if the connection is closed, or
    /// `Err(EncodeOnSend)` on a codec error. Does not touch the socket, so it
    /// never blocks and never fails on a transport error.
    pub fn enqueue(&mut self, msg: DistMessage) -> Result<(), TlsDistTokioError> {
        self.state.enqueue_message(msg)
    }

    /// Frame one preencoded send through this exact negotiated connection.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)] // Exact source return must not allocate on rejection.
    pub fn prepare_preencoded_send(
        &self,
        send: PreparedDistSend,
    ) -> Result<PreparedDistFrame, PreparedDistSendFailure> {
        let Some(connection) = self.state.connection.as_ref() else {
            return Err(PreparedDistSendFailure::connection_closed(send));
        };
        connection.prepare_preencoded_send(send)
    }

    /// Frame one preencoded spawn request through this negotiated connection.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)] // Exact source return must not allocate on rejection.
    pub fn prepare_preencoded_spawn_request(
        &self,
        request: PreparedDistSpawnRequest,
    ) -> Result<PreparedDistFrame, PreparedDistSpawnRequestFailure> {
        let Some(connection) = self.state.connection.as_ref() else {
            return Err(PreparedDistSpawnRequestFailure::connection_closed(request));
        };
        connection.prepare_preencoded_spawn_request(request)
    }

    /// Frame one spawn reply through this negotiated connection.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)] // Exact source return must not allocate on rejection.
    pub fn prepare_preencoded_spawn_reply(
        &self,
        reply: PreparedDistSpawnReply,
    ) -> Result<PreparedDistFrame, PreparedDistSpawnReplyFailure> {
        let Some(connection) = self.state.connection.as_ref() else {
            return Err(PreparedDistSpawnReplyFailure::connection_closed(reply));
        };
        connection.prepare_preencoded_spawn_reply(reply)
    }

    /// Admit one complete prepared frame as the durable FIFO write head.
    ///
    /// Admission is allocation-free and source-conserving. It succeeds only
    /// when older output has drained and the frame fits the configured output
    /// bound. [`Self::try_flush`] advances one retained chunk, capped to the
    /// TLS plaintext feed window, per call.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)] // Exact frame return must not allocate on refusal.
    pub fn enqueue_prepared(
        &mut self,
        frame: PreparedDistFrame,
    ) -> Result<(), PreparedFrameAdmissionFailure> {
        self.state.admit_prepared_frame(frame)
    }

    /// Admit, publish caller state once, then install one prepared FIFO head.
    ///
    /// `publish` runs only after exact-connection, queue, and size preflight.
    /// A rejection returns the exact frame before it becomes writable.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)] // Exact frame return must not allocate on refusal.
    pub fn enqueue_prepared_with<PublicationError>(
        &mut self,
        frame: PreparedDistFrame,
        publish: impl FnOnce() -> Result<(), PublicationError>,
    ) -> Result<(), PreparedFrameCommitFailure<PublicationError>> {
        if let Err(kind) = self.state.preflight_prepared_frame(&frame) {
            return Err(PreparedFrameCommitFailure::Admission(
                PreparedFrameAdmissionFailure::new(kind, frame),
            ));
        }
        if let Err(error) = publish() {
            return Err(PreparedFrameCommitFailure::Publication { error, frame });
        }
        self.state.install_prepared_frame(frame);
        Ok(())
    }

    /// Compute the exact combined ETF token-plus-payload allowance for one
    /// prepared send on this live negotiated connection.
    #[doc(hidden)]
    pub fn prepared_send_term_budget(
        &self,
        from: &erly_symbols::Pid,
        target: &crate::PreparedDistSendTarget,
    ) -> Result<usize, crate::PreparedDistSendFailureKind> {
        self.state.prepared_send_term_budget(from, target)
    }

    /// Compute the exact options, token, and arguments allowance for one prepared
    /// spawn request on this live negotiated connection.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)] // The fields are the op-29 wire tuple.
    pub fn prepared_spawn_request_term_budget(
        &self,
        request_id: &erly_symbols::Ref,
        from: &erly_symbols::Pid,
        group_leader: &erly_symbols::Pid,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Result<usize, crate::PreparedDistSpawnRequestFailureKind> {
        self.state.prepared_spawn_request_term_budget(
            request_id,
            from,
            group_leader,
            module,
            function,
            arity,
        )
    }

    /// Bound this reply's optional token by the original live write cap.
    #[doc(hidden)]
    pub fn prepared_spawn_reply_term_budget(
        &self,
        reply: &crate::PreparedDistSpawnReply,
    ) -> Result<usize, crate::PreparedDistSpawnReplyFailureKind> {
        self.state.prepared_spawn_reply_term_budget(reply)
    }

    /// Queue one OTP net-ticktime transition auxiliary tick without flushing.
    ///
    /// The tick stays in the ordinary output buffer for [`Self::try_flush`] or
    /// the next poll cycle, so a backpressured peer never blocks the caller.
    /// OTP skips visible peers which already have pending output and queues the
    /// tick for hidden peers regardless of pending output.
    ///
    /// Returns `Ok(true)` when a tick was queued and `Ok(false)` for the
    /// visible-peer/pending-output skip case.
    ///
    /// # Errors
    ///
    /// Returns [`TlsDistTokioError::Closed`] after the connection closes.
    pub fn enqueue_aux_tick(&mut self) -> Result<bool, TlsDistTokioError> {
        if self.state.closed_signaled {
            return Err(TlsDistTokioError::Closed);
        }
        self.state.enqueue_aux_tick()
    }

    /// NON-BLOCKING partial flush over TLS: encrypt and push as many queued bytes
    /// to the socket as it accepts right now, returning the number of *plaintext*
    /// bytes drained from the write buffer (`0` if nothing could move).
    ///
    /// The rustls counterpart of the plaintext
    /// `crate::tokio::DistConnection::try_flush`. It never awaits, so a
    /// slow peer leaves the residual queued (observable via
    /// [`Self::pending_write_bytes`]) instead of stalling the caller. That is
    /// the property the plaintext `poll_inner` non-blocking flush and the
    /// busy-dist accumulating producer both rely on. Drive this each serve-loop
    /// cycle after [`Self::enqueue`]; the buffer accumulates across cycles until
    /// the peer drains.
    ///
    /// Returns `Err(Closed)` if the connection is closed. A genuine socket write
    /// error surfaces as `Err(Write(_))`; the caller closes the connection as it
    /// would for a failed [`AsyncAdapter::send`]. A merely-not-writable socket is
    /// `Ok(_)`, not an error.
    pub fn try_flush(&mut self) -> Result<usize, TlsDistTokioError> {
        if self.state.closed_signaled {
            return Err(TlsDistTokioError::Closed);
        }
        let stream = self.tls_stream.as_mut().ok_or(TlsDistTokioError::Closed)?;
        try_flush_tls_write_buf(stream, &mut self.state)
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
    /// Returns `Ok(())` when every queued byte lands. On flush failure,
    /// captures the typed write error into the close reason
    /// (`NodeDownReason::SendNetTickFailed` when the buffer held only the
    /// tick; `NodeDownReason::ConnectionClosed` when user data was also
    /// queued), signals the connection closed, and returns
    /// `Err(TlsDistTokioError::Closed)`. The typed close reason is delivered
    /// via `DistEvent::Closed` on the next [`AsyncAdapter::poll`] call (which
    /// drains queued protocol events ahead of the terminal closed state) and
    /// is also observable on [`Self::lifecycle_events`].
    ///
    /// Returns [`TlsDistTokioError::WriteBufferFull`] without sending when the
    /// write buffer has already reached `max_pending_writes_bytes`.
    ///
    /// This method does NOT read inbound data and therefore does NOT
    /// consume or discard application messages (monitor DOWN, RPC
    /// replies, gen_server calls, etc.) that the peer may have
    /// pipelined.  Those messages remain available from the next
    /// [`AsyncAdapter::poll`] call.
    ///
    /// OTP's `net_tick` mechanism (`dist_util.erl:con_loop`) works the
    /// same way: ticks are sent on the write path, while the read path
    /// (driven by the `poll` loop) is the only place where inbound tick
    /// replies and the net_ticktime deadline are checked. Combining tick
    /// and read into one method would discard pipelined application
    /// frames; OTP keeps the two paths separate.
    pub async fn health_check(&mut self) -> Result<(), TlsDistTokioError> {
        if self.state.closed_signaled {
            return Err(TlsDistTokioError::Closed);
        }
        // The watermark lives here, not inside `enqueue_tick`. `health_check`
        // is the on-demand tick with no OTP analogue: it ticks regardless of
        // queued data, so it is the caller that can genuinely overrun the
        // buffer, and refusing it costs only this call. The periodic path in
        // `poll_inner` must never be refused -- `should_send_tick`'s
        // hidden-peer clause ticks a backpressured peer on purpose, and an
        // error out of `enqueue_tick()?` there would discard that turn's
        // inbound events. Same placement, and the same reasoning, as the
        // plaintext sibling's `health_check`.
        let pending_bytes = self.state.pending_write_bytes();
        if self.state.prepared_write.is_some()
            || pending_bytes >= self.state.max_pending_writes_bytes
        {
            return Err(TlsDistTokioError::WriteBufferFull { pending_bytes });
        }
        // A health check is a dedicated tick send. Capture idleness BEFORE
        // enqueueing so a flush failure on an otherwise-idle connection is
        // attributable to the tick (`SendNetTickFailed`), mirroring the
        // blocking driver and OTP's `{send_net_tick_failed, Error}`. When
        // user data is also queued the cause is unattributable
        // (`ConnectionClosed`).
        let tick_was_idle = !self.state.has_pending_writes();
        self.state.enqueue_tick()?;
        let stream = self.tls_stream.as_mut().ok_or(TlsDistTokioError::Closed)?;
        match flush_tls_write_buf(stream, &mut self.state).await {
            Ok(()) => Ok(()),
            Err(source) => {
                let reason = if tick_was_idle {
                    // Thread the typed transport error into the variant so
                    // callers see the cause at event-emission time.
                    NodeDownReason::SendNetTickFailed {
                        source: std::sync::Arc::new(source),
                    }
                } else {
                    drop(source);
                    NodeDownReason::ConnectionClosed
                };
                // Record the attributed close on the lifecycle stream (a
                // `PeerClosed { reason }` then `Closed`, observable via
                // `lifecycle_events()`), and queue the typed close event so
                // the next poll delivers it -- the shared close owner must
                // leave one terminal delivery, not a bare `Err(Closed)`.
                let events = self.state.signal_closed(reason, vec![]);
                self.state.event_queue.extend(events);
                Err(TlsDistTokioError::Closed)
            }
        }
    }

    /// Flush pending writes and close the TLS connection gracefully.
    ///
    /// Close is best-effort and never fails: the return is always
    /// `Ok(())`. A pending write buffer gets one non-blocking flush pass
    /// (residual bytes against a stalled peer are dropped; the socket close
    /// below tears the connection down regardless), and the `close_notify`
    /// exchange is bounded at two seconds -- past that bound the socket is
    /// closed synchronously in [`Drop`] without waiting for the peer. A
    /// caller that must know whether every byte reached the peer drives
    /// [`Self::try_flush`] to `0` pending bytes before calling this.
    pub async fn close(mut self) -> Result<(), TlsDistTokioError> {
        self.close_in_place().await
    }

    async fn close_in_place(&mut self) -> Result<(), TlsDistTokioError> {
        let stream = match self.tls_stream.as_mut() {
            Some(s) => s,
            None => return Ok(()),
        };

        // Best-effort flush: push whatever the socket accepts right now, but
        // never block. A peer that stopped reading should not be able to hang
        // our shutdown; the residual is dropped on the floor (the socket close
        // below tears down the connection regardless).
        if self.state.has_pending_writes() {
            let _ = try_flush_tls_write_buf(stream, &mut self.state);
        }

        // Bounded graceful shutdown: a TLS close_notify exchange requires the
        // peer to read and respond. A stalled peer (the exact scenario this
        // connection might be torn down for) would otherwise wedge shutdown
        // forever. Bound it; if the peer does not cooperate within the bound,
        // fall through to the synchronous socket close in Drop.
        let _ = ::tokio::time::timeout(std::time::Duration::from_secs(2), stream.shutdown()).await;
        self.tls_stream.take();
        Ok(())
    }
}

impl<S> Drop for TlsDistConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    fn drop(&mut self) {
        // Synchronous drop: just take the stream and let the OS close it.
        // Callers that want a clean close should call `.close().await`.
        self.tls_stream.take();
    }
}

// ---------------------------------------------------------------------------
// AsyncAdapter impl
// ---------------------------------------------------------------------------

impl<S> AsyncAdapter for TlsDistConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    type Error = TlsDistTokioError;

    /// Encode the message and drain queued plaintext and encrypted TLS records
    /// to the underlying stream before returning success.
    ///
    /// If cancelled during the final TLS flush, accepted plaintext stays
    /// consumed. Drive [`Self::try_flush`] or [`AsyncAdapter::poll`] to drain
    /// records still pending in rustls before parking the connection. For a
    /// custom buffered underlying stream, these methods do not guarantee
    /// resumption of a cancelled flush after rustls has drained its records.
    async fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistTokioError> {
        if self.state.closed_signaled {
            return Err(TlsDistTokioError::Closed);
        }
        self.state.enqueue_message(msg)?;

        let stream = self.tls_stream.as_mut().ok_or(TlsDistTokioError::Closed)?;
        // on flush failure, signal the connection closed so that
        // lifecycle_events() surfaces PeerClosed+Closed and subsequent calls
        // see TlsDistTokioError::Closed. OTP's dist_util.erl:con_loop tears
        // down on any write error (?shutdown2, lines 660-661).
        match flush_tls_write_buf(stream, &mut self.state).await {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = self
                    .state
                    .signal_closed(NodeDownReason::ConnectionClosed, vec![]);
                Err(e)
            }
        }
    }

    fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<TlsDistTokioError>> {
        // Terminal state resolves before any retryable classification: a
        // known-closed connection must answer `Fatal(Closed)`, never the
        // backpressure-shaped `BufferFull`, whose contract promises a healthy
        // connection and a later retry. The closed flag does not clear the
        // retained `prepared_write` / watermark owners, so a post-close
        // enqueue could otherwise trip the check below and be misread as
        // backpressure. QUIC's dispatch checks `closed_signaled` first for
        // the same reason.
        if self.state.closed_signaled {
            return Err(EnqueueError::Fatal(TlsDistTokioError::Closed));
        }
        // The watermark is checked here, before the message is handed over,
        // so a refusal can hand it back. `TlsDistConnection::enqueue` applies the
        // identical predicate, so its own `WriteBufferFull` is unreachable
        // once this one has passed.
        let pending_bytes = self.state.write_buf_len();
        if self.state.prepared_write.is_some()
            || pending_bytes >= self.state.max_pending_writes_bytes
        {
            return Err(EnqueueError::BufferFull {
                msg: Box::new(msg),
                pending_bytes,
            });
        }
        TlsDistConnection::enqueue(self, msg).map_err(EnqueueError::Fatal)
    }

    fn try_flush(&mut self) -> Result<usize, TlsDistTokioError> {
        TlsDistConnection::try_flush(self)
    }

    fn pending_write_bytes(&self) -> usize {
        TlsDistConnection::pending_write_bytes(self)
    }

    /// Receive available events, waiting until at least one arrives.
    ///
    /// Drives the connection loop: sends pending ticks, reads inbound bytes,
    /// feeds the codec, and returns any decoded events.
    async fn poll(&mut self) -> Result<Vec<DistEvent>, TlsDistTokioError> {
        // Queued protocol events are delivered before the terminal close
        // check, so events decoded before a close -- including a close
        // signalled outside `poll` -- reach the caller ahead of the
        // terminal state, matching the plaintext sibling.
        if !self.state.event_queue.is_empty() {
            return Ok(self.state.drain_event_queue_counted());
        }

        if self.state.closed_signaled {
            return Err(TlsDistTokioError::Closed);
        }

        let stream = self.tls_stream.as_mut().ok_or(TlsDistTokioError::Closed)?;

        if self.state.is_peer_not_responding() {
            let events = self
                .state
                .signal_closed(NodeDownReason::NetTickTimeout, vec![]);
            return Ok(events);
        }

        // Send a tick if overdue, then flush. Capture whether the connection
        // was idle (no pending user data) BEFORE enqueueing the tick: a flush
        // failure is attributable to the tick itself ONLY when the buffer held
        // nothing but the tick. That mirrors the blocking driver's dedicated
        // tick-send path and OTP's
        // `?shutdown2(Data, {send_net_tick_failed, Error})`
        // (`dist_util.erl:661`). When user data is also queued the failure is
        // unattributable and folds to `ConnectionClosed`, as OTP does.
        let tick_was_idle = !self.state.has_pending_writes();
        let tick_sent = self.state.should_send_tick();
        if tick_sent {
            self.state.enqueue_tick()?;
        }

        // Flush pending writes NON-BLOCKING. A blocking `flush_tls_write_buf`
        // (`write_all`) here would stall the whole poll on a never-reading /
        // stalled TLS peer: a concurrent multi-peer driver
        // (`futures::join_all` over every peer's poll) completes only when EVERY
        // peer's future is ready, so one peer parked in `write_all` on a full
        // socket wedges the shared serve loop and hides traffic on every OTHER
        // peer. This is the exact wedge the plaintext `poll_inner` non-blocking
        // flush fixed; `try_flush_tls_write_buf` gives TLS the same property --
        // it pushes whatever the socket accepts right now and leaves the residual
        // queued (observable via `pending_write_bytes`). A genuinely dead peer is
        // caught by the `is_peer_not_responding` net-tick deadline above, not by
        // blocking on the write side. WouldBlock is `Ok(_)`, not an error; only a
        // REAL transport error surfaces as `Err`, folded to a close as before.
        let flush_result = if self.state.has_pending_writes() || tls_wants_write(stream) {
            Some(try_flush_tls_write_buf(stream, &mut self.state))
        } else {
            None
        };
        if let Some(Err(flush_err)) = flush_result {
            // The flush failed. Attribute the cause: a tick-only buffer
            // (idle connection, flush_err attributable to the tick) folds
            // to `SendNetTickFailed` with the typed source; anything else
            // (user data, possibly mixed with a tick) folds to
            // `ConnectionClosed`, as OTP does.
            let reason = if tick_sent && tick_was_idle {
                NodeDownReason::SendNetTickFailed {
                    source: std::sync::Arc::new(flush_err),
                }
            } else {
                drop(flush_err);
                NodeDownReason::ConnectionClosed
            };
            let events = self.state.signal_closed(reason, vec![]);
            return Ok(events);
        }

        // Read until the codec decodes something or the tick interval runs out.
        //
        // One read per call is not enough. A read that lands mid-frame, or that
        // completes a fragment the `DFLAG_FRAGMENTS` reassembler buffers rather
        // than decodes, produces no decoder events at all -- and returning
        // `Ok(vec![])` there is indistinguishable from "the peer sent nothing".
        // A driver that parks between polls then sleeps out its idle interval
        // with the next chunk already decrypted and waiting, and inbound
        // throughput collapses to one read per park. See the plaintext
        // sibling's `poll_inner` for the full derivation and the measurement;
        // this is the same defect over the same codec, and both are now what
        // the blocking driver has always done.
        //
        // Idle cost is unchanged: with nothing to read the first `timeout`
        // consumes the whole window and returns `Elapsed`, one wakeup per call.
        // So is the return cadence for anything that decodes -- a tick, a
        // complete frame, a `Closed` all return on the first pass, so the tick
        // send and the dead-peer deadline (serviced once per call, above) keep
        // their timing.
        let read_timeout = self.state.tick_interval;
        let deadline = time::Instant::now().checked_add(read_timeout);
        let mut window = read_timeout;
        loop {
            self.state.read_buf.clear();

            let read_result = match deadline {
                Some(_) => time::timeout(window, stream.read_buf(&mut self.state.read_buf))
                    .await
                    .ok(),
                None => Some(stream.read_buf(&mut self.state.read_buf).await),
            };
            let n = match read_result {
                Some(Ok(n)) => n,
                Some(Err(e)) => {
                    // A read error here is terminal, never retryable: rustls
                    // reports a clean TLS close (peer close_notify) as
                    // `Ok(0)` -- the arm below -- and an EOF without
                    // close_notify, or an OS transport failure, as a read
                    // error. Retire the connection through the shared
                    // `signal_closed` owner (publishing the exactly-once
                    // `Closed` event and setting the flag every later
                    // operation checks) before surfacing the typed source,
                    // mirroring the send path's flush-failure treatment.
                    // Leaving the flag clear would let a direct adapter
                    // caller keep driving a dead connection through its
                    // live path.
                    let _ = self
                        .state
                        .signal_closed(NodeDownReason::ConnectionClosed, vec![]);
                    return Err(TlsDistTokioError::Read(e));
                }
                None => {
                    return Ok(vec![]);
                }
            };

            if n == 0 {
                let events = self
                    .state
                    .signal_closed(NodeDownReason::ConnectionClosed, vec![]);
                return Ok(events);
            }

            let raw_events = self.state.feed_read_buf(n);

            if raw_events.is_empty() {
                // Bytes consumed, nothing decoded: the read landed mid-frame or
                // the codec buffered a fragment for reassembly. Keep reading
                // instead of reporting a quiet peer.
                if let Some(deadline) = deadline {
                    window = deadline.saturating_duration_since(time::Instant::now());
                    if window.is_zero() {
                        return Ok(vec![]);
                    }
                }
                continue;
            }

            let mut out = Vec::with_capacity(raw_events.len());
            for event in raw_events {
                match event {
                    DistEvent::BadFrame { .. } => {
                        // BadFrame must surface DistEvent::Closed (via
                        // signal_closed) in the Ok return, mirroring the EOF and
                        // NetTickTimeout paths. OTP's dist_util.erl:con_loop surfaces
                        // all disconnection reasons as nodedown signals regardless of
                        // cause (connection_closed reason per NodeDownReason docs).
                        // Earlier decoded events in the same read are preserved
                        // ahead of the close, in wire order.
                        let events = self
                            .state
                            .signal_closed(NodeDownReason::ConnectionClosed, out);
                        return Ok(events);
                    }
                    DistEvent::Tick => {
                        self.state.ticks_received += 1;
                        self.state.push_lifecycle(DistConnectionEvent::TickReceived);
                        // Ticks are not surfaced to the caller.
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

            return Ok(out);
        }
    }

    fn negotiated_flags(&self) -> DFlags {
        self.state.negotiated_flags()
    }
}

// ---------------------------------------------------------------------------
// I/O helpers
// ---------------------------------------------------------------------------

fn scale_backpressure_pct(cap: usize, pct: u8) -> usize {
    let pct = usize::from(pct);
    (cap / 100) * pct + ((cap % 100) * pct) / 100
}

/// Flush the state's write buffer to the TLS stream.
///
/// Advances `state.write_buf` and write accounting immediately after every
/// plaintext chunk accepted by `tokio-rustls` so cancelling the future mid-send
/// never leaves already-accepted plaintext queued in the adapter buffer.
pub(crate) async fn flush_tls_write_buf<S>(
    stream: &mut TlsStream<S>,
    state: &mut TlsDistState,
) -> Result<(), TlsDistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    debug_assert!(
        state.prepared_write.is_none(),
        "blocking flush is not used for a bounded prepared frame"
    );
    while !state.write_buf.is_empty() {
        match stream.write(&state.write_buf).await {
            Ok(0) => {
                return Err(TlsDistTokioError::Write(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                )));
            }
            Ok(n) => {
                state.write_buf.advance(n);
                state.bytes_sent += n as u64;
                state.last_write_at = Instant::now();
                state.check_backpressure();
            }
            Err(e) => return Err(TlsDistTokioError::Write(e)),
        }
    }
    // TLS can accept the last plaintext while its socket is backpressured.
    // Drain those encrypted records before reporting a successful send.
    stream.flush().await.map_err(TlsDistTokioError::Write)
}

/// Upper bound on plaintext handed to rustls per `poll_write` call in the
/// non-blocking flush.
///
/// rustls' `Writer::write` buffers everything it is given into an internal send
/// buffer with no back-pressure of its own, and tokio-rustls' `poll_write`
/// reports every byte consumed even when the socket underneath refused the
/// resulting TLS records (it returns `Ready(Ok(pos))` with an internal
/// would-block; see tokio-rustls `common/mod.rs`). So handing rustls the WHOLE
/// write buffer at once would drain `write_buf` into rustls' invisible send
/// buffer even against a peer that is not reading, defeating the `+zdbbl`
/// watermark that reads off `pending_write_bytes`. Feeding in bounded windows,
/// and only while rustls' send buffer has already drained (see
/// [`try_flush_tls_write_buf`]), keeps the residual visible in `write_buf` to
/// within one window.
const TLS_FEED_WINDOW: usize = 16 * 1024;

/// Whether rustls still holds TLS records it wants to write to the socket.
///
/// When `true`, rustls has already-encrypted bytes buffered that have not
/// reached the peer; feeding it more plaintext would pile up in that invisible
/// buffer. [`try_flush_tls_write_buf`] gates on this so a stalled peer's backlog
/// stays in `write_buf` (visible to `+zdbbl`) instead.
fn tls_wants_write<S>(stream: &TlsStream<S>) -> bool
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match stream {
        TlsStream::Client(s) => s.get_ref().1.wants_write(),
        TlsStream::Server(s) => s.get_ref().1.wants_write(),
    }
}

/// NON-BLOCKING partial flush of the write buffer over the TLS stream: encrypt
/// and push as many pending bytes to the socket as it will accept RIGHT NOW,
/// leaving the rest queued. Returns the number of *plaintext* bytes drained from
/// `write_buf`.
///
/// The rustls counterpart of the plaintext `try_flush_write_buf`. Where that
/// drives `TcpStream::try_write` directly, TLS has to go through rustls'
/// encrypt-then-write pipeline, which tokio-rustls exposes only via the async
/// `AsyncWrite` methods. We drive those with a no-op waker and treat `Pending`
/// as WouldBlock, never awaiting. One stalled peer therefore cannot wedge a
/// shared serve loop (the same guarantee the plaintext `poll_inner` non-blocking
/// flush gives).
///
/// Back-pressure fidelity is the subtle part. rustls buffers plaintext into an
/// internal send buffer that has no natural limit, and tokio-rustls' `poll_write`
/// reports plaintext as consumed even when the socket refused the encrypted
/// records. Handing rustls the whole buffer would therefore empty `write_buf`
/// even against a never-reading peer, so `+zdbbl` (which watches
/// `pending_write_bytes`) would never trip. To avoid that we:
///
/// 1. Flush rustls' already-buffered records first (`poll_flush`). If the socket
///    cannot take them (`Pending`), STOP without feeding more; the backlog
///    stays in `write_buf`, which is exactly what makes the watermark climb.
/// 2. Only once rustls' send buffer has drained, feed the next bounded
///    [`TLS_FEED_WINDOW`] of plaintext. This bounds the amount that can sit
///    invisibly inside rustls to one window, keeping `pending_write_bytes`
///    representative.
///
/// A real socket error (anything other than WouldBlock) is returned as
/// [`TlsDistTokioError::Write`]; the caller maps it to a close as with
/// [`flush_tls_write_buf`].
pub(crate) fn try_flush_tls_write_buf<S>(
    stream: &mut TlsStream<S>,
    state: &mut TlsDistState,
) -> Result<usize, TlsDistTokioError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Some(frame) = state.prepared_write.as_mut() {
        let mut cx = Context::from_waker(Waker::noop());
        if tls_wants_write(stream) {
            match Pin::new(&mut *stream).poll_flush(&mut cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Pending => return Ok(0),
                Poll::Ready(Err(error)) => return Err(TlsDistTokioError::Write(error)),
            }
        }
        let front = frame.front_chunk();
        let offered = &front[..front.len().min(TLS_FEED_WINDOW)];
        let written = match Pin::new(&mut *stream).poll_write(&mut cx, offered) {
            Poll::Ready(Ok(n)) => n,
            Poll::Pending => 0,
            Poll::Ready(Err(error)) => return Err(TlsDistTokioError::Write(error)),
        };
        if written != 0 {
            frame.advance_front(written);
            state.bytes_sent += written as u64;
            state.last_write_at = Instant::now();
            if frame.is_empty() {
                state.prepared_write = None;
            }
            state.check_backpressure();
        }
        return Ok(written);
    }
    if state.write_buf.is_empty() && !tls_wants_write(stream) {
        return Ok(0);
    }

    // A no-op waker: we poll the AsyncWrite methods once and interpret `Pending`
    // as "socket not writable right now". No task is registered for wakeup; the
    // serve loop re-drives this each cycle (mirroring the plaintext accumulating
    // producer, which is likewise re-driven rather than waker-scheduled).
    let mut cx = Context::from_waker(Waker::noop());
    let start_len = state.write_buf.len();
    let mut write_err = None;

    loop {
        // 1. Drive rustls' buffered TLS records onto the socket before feeding
        //    any more plaintext. If the socket is full, leave the residual (both
        //    in rustls and in write_buf) queued and return.
        if tls_wants_write(stream) {
            match Pin::new(&mut *stream).poll_flush(&mut cx) {
                Poll::Ready(Ok(())) => {}
                Poll::Pending => break,
                Poll::Ready(Err(e)) => {
                    write_err = Some(e);
                    break;
                }
            }
        }

        // 2. rustls' send buffer is drained. Feed the next bounded window of
        //    plaintext (encrypts into rustls + attempts a socket write). The loop
        //    then returns to step 1 to push whatever records that produced.
        if state.write_buf.is_empty() {
            break;
        }
        let end = state.write_buf.len().min(TLS_FEED_WINDOW);
        match Pin::new(&mut *stream).poll_write(&mut cx, &state.write_buf[..end]) {
            // A zero-length write is not expected; treat it as "not accepting
            // more" to avoid spinning.
            Poll::Ready(Ok(0)) => break,
            Poll::Ready(Ok(n)) => {
                state.write_buf.advance(n);
            }
            Poll::Pending => break,
            Poll::Ready(Err(e)) => {
                write_err = Some(e);
                break;
            }
        }
    }

    let flushed = start_len - state.write_buf.len();
    if flushed > 0 {
        state.bytes_sent += flushed as u64;
        state.last_write_at = Instant::now();
        state.check_backpressure();
    }
    if let Some(e) = write_err {
        return Err(TlsDistTokioError::Write(e));
    }
    Ok(flushed)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crate::tokio::DistConnectionEvent;
    use crate::{
        DFlags, DistEvent, Framing, Handshake, HandshakeEvent, HandshakeIdentity, HandshakeRole,
        PeerInfo, PreencodedEtfTerm, PreparedDistSend, PreparedDistSendTarget,
        PreparedFrameAdmissionFailureKind,
    };
    use erly_etf::{Term, encode_term};
    use erly_symbols::{Atom, NodeName, Pid};

    use super::{LIFECYCLE_QUEUE_CAPACITY, TlsDistState};

    /// Run a sans-io initiator+acceptor handshake to completion and return
    /// the `Connection` for each side. Used to build a `TlsDistState` with a
    /// real state machine without needing a live network.
    fn make_connection_pair() -> (crate::Connection, crate::Connection) {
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
        let mut init_conn: Option<crate::Connection> = None;
        let mut accept_conn: Option<crate::Connection> = None;

        // Wrap in Option to allow consuming via into_connection_with_remainder.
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
                    let hs = opt_acceptor.take().unwrap();
                    let (c, _) = hs
                        .into_connection_with_remainder()
                        .expect("acceptor handshake complete");
                    accept_conn = Some(c);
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
            if init_conn.is_some() && accept_conn.is_some() {
                break;
            }
        }

        (
            init_conn.expect("initiator connection not built"),
            accept_conn.expect("acceptor connection not built"),
        )
    }

    fn make_state(connection: crate::Connection) -> TlsDistState {
        make_state_with_flags(connection, DFlags::default())
    }

    /// `DFlags::default()` does NOT include `Published`, so the default state
    /// models a *hidden* peer. Tests that mean "visible" must set the flag
    /// explicitly.
    fn make_state_with_flags(
        connection: crate::Connection,
        negotiated_flags: DFlags,
    ) -> TlsDistState {
        let peer_info = PeerInfo {
            name: NodeName::parse("acceptor@127.0.0.1").expect("valid"),
            creation: 2,
        };
        TlsDistState::new(
            connection,
            peer_info,
            negotiated_flags,
            Duration::from_secs(60),
            4,
            Duration::from_secs(15),
            16 * 1024 * 1024,
            50,
            25,
            Instant::now(),
            NodeName::parse("initiator@127.0.0.1").expect("valid"),
            1,
        )
    }

    fn prepared_frame(state: &TlsDistState) -> crate::PreparedDistFrame {
        let node = Atom::known("initiator@127.0.0.1");
        let from = Pid::new(node.clone(), 7, 0, 1);
        let mut body = Vec::new();
        encode_term(&Term::Atom(Atom::known("payload")), &mut body);
        let message = PreencodedEtfTerm::try_from_chunks(vec![body.into_boxed_slice()])
            .expect("non-empty ETF body");
        state
            .connection
            .as_ref()
            .expect("live connection")
            .prepare_preencoded_send(PreparedDistSend::new(
                from,
                PreparedDistSendTarget::RegName {
                    name: Atom::known("registered_server"),
                    priority: false,
                },
                None,
                message,
            ))
            .expect("prepared frame")
    }

    #[test]
    fn prepared_admission_returns_exact_frame_on_busy_and_limit() {
        let (connection, _) = make_connection_pair();
        let mut state = make_state(connection);
        state.write_buf.extend_from_slice(&[0xff]);
        let frame = prepared_frame(&state);
        let failure = state
            .admit_prepared_frame(frame)
            .expect_err("older plaintext blocks admission");
        let (kind, frame) = failure.into_parts();
        assert_eq!(
            kind,
            PreparedFrameAdmissionFailureKind::QueueBusy { pending_bytes: 1 }
        );
        state.write_buf.clear();
        state.max_pending_writes_bytes = frame.remaining_len() - 1;
        state
            .admit_prepared_frame(frame)
            .expect("over-watermark prepared frame admits when queue is empty");
        assert!(state.prepared_write.is_some());
        let another = prepared_frame(&state);
        let failure = state
            .admit_prepared_frame(another)
            .expect_err("older prepared write blocks admission");
        let (kind, _returned) = failure.into_parts();
        assert_eq!(
            kind,
            PreparedFrameAdmissionFailureKind::QueueBusy {
                pending_bytes: state.pending_write_bytes(),
            }
        );
    }

    #[test]
    fn prepared_admission_rejects_foreign_connection_and_returns_exact_frame() {
        let (owner_connection, _) = make_connection_pair();
        let (foreign_connection, _) = make_connection_pair();
        let mut owner = make_state(owner_connection);
        let mut foreign = make_state(foreign_connection);
        let frame = prepared_frame(&foreign);
        let failure = owner
            .admit_prepared_frame(frame)
            .expect_err("foreign connection cannot admit prepared frame");
        let (kind, frame) = failure.into_parts();
        assert_eq!(kind, PreparedFrameAdmissionFailureKind::ForeignConnection);
        foreign
            .admit_prepared_frame(frame)
            .expect("exact owner admits returned frame");
    }

    /// a `DistEvent::Tick` in `event_queue` is counted in
    /// `ticks_received` and emits a `TickReceived` lifecycle event when
    /// drained via `drain_event_queue_counted`.
    ///
    /// Before the fix, `poll` used `event_queue.drain(..).collect()` without
    /// tick accounting, so ticks that arrived via the handshake-remainder path
    /// (pushed into `event_queue` by `build_tls_connection`) escaped counting.
    #[test]
    fn tick_in_event_queue_is_counted_on_drain() {
        let (conn, _) = make_connection_pair();
        let mut state = make_state(conn);

        // Drain the initial HandshakeBegin + HandshakeComplete lifecycle events.
        state.drain_lifecycle_events();

        // Inject a Tick directly into event_queue, simulating the remainder
        // path in `build_tls_connection` (handshake.rs:559).
        state.event_queue.push_back(DistEvent::Tick);
        assert_eq!(state.ticks_received, 0, "baseline: no ticks counted yet");

        let out = state.drain_event_queue_counted();

        // Ticks are consumed (not surfaced to the caller).
        assert!(
            out.is_empty(),
            "Tick must not be surfaced to caller; got: {out:?}"
        );
        assert_eq!(state.ticks_received, 1, "tick must be counted after drain");

        let lifecycle = state.drain_lifecycle_events();
        assert!(
            lifecycle
                .iter()
                .any(|e| matches!(e, DistConnectionEvent::TickReceived)),
            "TickReceived lifecycle event must be emitted; got: {lifecycle:?}"
        );
    }

    /// `should_send_tick` must return false when a *visible* peer's send
    /// queue has pending bytes, even if the tick interval has elapsed.
    ///
    /// Mirrors OTP `dist_util.erl:1231-1234` `need_to_tick/4` clauses 1 and 2:
    /// when there is pending data in the send queue, the peer is already
    /// receiving data; the tick is redundant. Clause 3 does not apply because
    /// the peer set `DFLAG_PUBLISHED`.
    #[test]
    fn should_send_tick_false_when_pending_data_in_write_buf() {
        let (conn, _) = make_connection_pair();
        let mut state = make_state_with_flags(conn, DFlags::default().set(crate::DFlag::Published));

        // Wind last_write_at back past tick_interval so the timer alone would
        // fire, then verify it fires on an empty buffer.
        state.last_write_at =
            std::time::Instant::now() - state.tick_interval - std::time::Duration::from_millis(1);
        assert!(
            state.write_buf.is_empty(),
            "precondition: write buffer must be empty"
        );
        assert!(
            state.should_send_tick(),
            "should_send_tick must return true when interval elapsed and buffer is empty"
        );

        // Push a byte into the write buffer to simulate pending user data.
        state.write_buf.extend_from_slice(&[0xff]);
        assert!(
            !state.should_send_tick(),
            "should_send_tick must return false when write buffer has pending data"
        );

        // Drain the buffer; the tick should fire again.
        state.write_buf.clear();
        assert!(
            state.should_send_tick(),
            "should_send_tick must return true after write buffer is drained"
        );
    }

    /// `should_send_tick` must return true for a HIDDEN peer with pending
    /// writes when nothing has been read since the last tick.
    ///
    /// OTP `dist_util.erl:1235`, `need_to_tick(hidden, 0, _, _) -> true`:
    /// the pending-write argument is ignored for a hidden peer. A hidden node
    /// only generates ticks when it receives one, so suppressing ours while
    /// writes are in flight risks it declaring us dead before they land.
    /// `send_aux_tick/2` (`dist_util.erl:1240`) splits the same way -- it
    /// returns `ok` without sending only for `publish_type = normal`.
    ///
    /// Fail-when-reverted: with only clauses 1 and 2 implemented, a hidden
    /// peer with a non-empty write buffer never ticks.
    #[test]
    fn should_send_tick_true_for_hidden_peer_with_pending_writes() {
        let (conn, _) = make_connection_pair();
        // `DFlags::default()` omits `Published`, i.e. a hidden peer.
        let mut state = make_state(conn);
        assert!(state.peer_is_hidden(), "precondition: peer must be hidden");

        state.last_write_at =
            std::time::Instant::now() - state.tick_interval - std::time::Duration::from_millis(1);
        state.write_buf.extend_from_slice(&[0xff]);

        assert!(
            state.should_send_tick(),
            "clause 3 must tick a hidden peer regardless of the send queue"
        );

        // Reading from the peer since the last tick withdraws clause 3: the
        // hidden node is evidently alive and generating its own traffic.
        state.bytes_received += 1;
        assert!(
            !state.should_send_tick(),
            "clause 3 requires RDiff == 0 (dist_util.erl:1200,1235)"
        );

        // Enqueueing a tick re-baselines the read counter, so a subsequent
        // idle interval qualifies again.
        state.enqueue_tick().expect("enqueue_tick");
        state.last_write_at =
            std::time::Instant::now() - state.tick_interval - std::time::Duration::from_millis(1);
        assert!(
            state.should_send_tick(),
            "the read baseline must advance with each tick"
        );
    }

    #[test]
    fn auxiliary_tick_matches_otp_visibility_and_pending_output_rules() {
        let (visible_conn, _) = make_connection_pair();
        let mut visible =
            make_state_with_flags(visible_conn, DFlags::default().set(crate::DFlag::Published));
        assert!(visible.enqueue_aux_tick().expect("idle visible aux tick"));
        assert_eq!(visible.write_buf.len(), 4);
        assert!(!visible.enqueue_aux_tick().expect("busy visible skip"));
        assert_eq!(visible.write_buf.len(), 4);

        let (hidden_conn, _) = make_connection_pair();
        let mut hidden = make_state(hidden_conn);
        hidden.write_buf.extend_from_slice(&[0xff]);
        assert!(hidden.enqueue_aux_tick().expect("busy hidden aux tick"));
        assert_eq!(hidden.write_buf.len(), 5);
    }

    #[test]
    fn periodic_tick_deadline_retains_phase_and_actual_traffic_eligibility() {
        let (conn, _) = make_connection_pair();
        let mut state = make_state_with_flags(conn, DFlags::default().set(crate::DFlag::Published));
        state
            .set_tick_configuration(Duration::from_secs(20), 100)
            .unwrap();
        let last_write = Instant::now() - Duration::from_millis(250);
        state.last_write_at = last_write;
        assert_eq!(
            state.next_tick_deadline(),
            Some(last_write + Duration::from_millis(200))
        );
        assert!(state.should_send_tick());
        state.set_net_ticktime(Duration::from_secs(40)).unwrap();
        assert_eq!(state.last_write_at, last_write);
        assert_eq!(
            state.next_tick_deadline(),
            Some(last_write + Duration::from_millis(400))
        );

        state.write_buf.extend_from_slice(&[1]);
        assert_eq!(
            state.next_tick_deadline(),
            None,
            "visible queued output suppresses periodic ticks"
        );
        state.negotiated_flags = DFlags::default();
        assert_eq!(
            state.next_tick_deadline(),
            Some(last_write + Duration::from_millis(400)),
            "hidden unread peer still needs its periodic tick"
        );
        state.bytes_received += 1;
        assert_eq!(
            state.next_tick_deadline(),
            None,
            "new hidden input withdraws the queued-output clause"
        );
        state.write_buf.clear();
        assert_eq!(
            state.next_tick_deadline(),
            Some(last_write + Duration::from_millis(400))
        );
        drop(state.connection.take());
        assert_eq!(state.next_tick_deadline(), None);
        assert!(!state.should_send_tick());
    }

    #[test]
    fn selected_tick_configuration_is_atomic_and_preserves_later_divisor() {
        let (conn, _) = make_connection_pair();
        let mut state = make_state(conn);
        state.not_responding_at = Instant::now() + Duration::from_secs(30);
        state.last_write_at = Instant::now() - Duration::from_secs(1);
        state
            .set_tick_configuration(Duration::from_secs(20), 100)
            .expect("admit the coordinator's tick configuration");
        assert_eq!(state.net_ticktime, Duration::from_secs(20));
        assert_eq!(state.tick_intensity, 100);
        assert_eq!(state.tick_interval, Duration::from_millis(200));
        assert!(state.should_send_tick());
        let remaining = state
            .not_responding_at
            .saturating_duration_since(Instant::now());
        assert!(remaining > Duration::from_secs(9) && remaining <= Duration::from_secs(10));

        let before = (
            state.net_ticktime,
            state.tick_intensity,
            state.tick_interval,
            state.not_responding_at,
        );
        for (time, intensity) in [
            (Duration::from_secs(20), 0),
            (Duration::from_secs(20), 1001),
            (Duration::from_millis(99), 100),
            (Duration::MAX, 4),
        ] {
            assert!(matches!(
                state.set_tick_configuration(time, intensity),
                Err(crate::tokio::tls::TlsDistTokioError::InvalidConfig { .. })
            ));
            assert_eq!(
                (
                    state.net_ticktime,
                    state.tick_intensity,
                    state.tick_interval,
                    state.not_responding_at
                ),
                before
            );
        }
        // `feed_bytes` must saturate instead of panicking if `last_read_at + net_ticktime`
        // exceeds the platform Instant ceiling.
        let saved_ticktime = state.net_ticktime;
        state.net_ticktime = Duration::MAX;
        let _ = state.feed_bytes(&[]);
        assert!(state.not_responding_at >= state.last_read_at);
        state.net_ticktime = saved_ticktime;
        state
            .set_net_ticktime(Duration::from_secs(10))
            .expect("change only the time");
        assert_eq!(state.tick_intensity, 100);
        assert_eq!(state.tick_interval, Duration::from_millis(100));
    }

    #[test]
    fn live_ticktime_change_updates_cadence_and_preserves_deadline_fraction() {
        let (conn, _) = make_connection_pair();
        let mut state = make_state_with_flags(conn, DFlags::default().set(crate::DFlag::Published));

        state.last_write_at = Instant::now() - Duration::from_secs(6);
        state.not_responding_at = Instant::now() + Duration::from_secs(30);
        assert!(!state.should_send_tick(), "6 seconds is inside 15 seconds");

        state
            .set_net_ticktime(Duration::from_secs(20))
            .expect("20 seconds over intensity 4 is valid");
        assert_eq!(state.tick_interval, Duration::from_secs(5));
        assert!(state.should_send_tick(), "6 seconds is past 5 seconds");
        let left = state
            .not_responding_at
            .saturating_duration_since(Instant::now());
        assert!(
            left > Duration::from_secs(9) && left <= Duration::from_secs(10),
            "half of the new deadline must remain, got {left:?}"
        );
    }

    #[test]
    fn refused_ticktime_change_leaves_tls_state_untouched() {
        let (conn, _) = make_connection_pair();
        let mut state = make_state(conn);
        let before = (
            state.net_ticktime,
            state.tick_interval,
            state.not_responding_at,
        );

        let error = state
            .set_net_ticktime(Duration::from_millis(3))
            .expect_err("3 ms over intensity 4 is below the one-millisecond floor");
        assert!(matches!(
            error,
            crate::tokio::tls::TlsDistTokioError::InvalidConfig { .. }
        ));
        assert_eq!(
            (
                state.net_ticktime,
                state.tick_interval,
                state.not_responding_at
            ),
            before
        );
    }

    /// The periodic tick path must not be refused by the outbound watermark.
    ///
    /// `should_send_tick`'s hidden-peer clause ticks a backpressured peer on
    /// purpose, and `poll_inner` propagates `enqueue_tick()?` BEFORE it reads.
    /// A watermark inside `enqueue_tick` would therefore turn a backpressured
    /// hidden peer's `poll` into `Err(WriteBufferFull)` and discard that
    /// turn's inbound events -- permanently, since the flush that would drain
    /// the buffer never runs.
    ///
    /// Fail-when-reverted: restore the watermark inside `enqueue_tick` and
    /// this returns `Err(WriteBufferFull)`.
    #[test]
    fn enqueue_tick_is_not_refused_by_the_outbound_watermark() {
        let (conn, _) = make_connection_pair();
        let mut state = make_state(conn);

        // Push the buffer past the cap, as a stalled peer would.
        let over = vec![0u8; state.max_pending_writes_bytes + 1];
        state.write_buf.extend_from_slice(&over);

        state
            .enqueue_tick()
            .expect("the periodic tick must never be refused by the watermark");
    }

    /// non-tick events in `event_queue` are surfaced to the caller
    /// and counted as `messages_received`.
    #[test]
    fn message_in_event_queue_is_surfaced_on_drain() {
        use crate::DistEvent;
        use erly_etf::Term;
        use erly_symbols::{Atom, Pid};

        let (conn, _) = make_connection_pair();
        let mut state = make_state(conn);
        state.drain_lifecycle_events();

        let from = Pid::new(
            Atom::from_latin1(b"acceptor@127.0.0.1").expect("valid atom"),
            1,
            0,
            2,
        );
        let msg = crate::DistMessage::RegSend {
            from,
            to_name: Atom::from_latin1(b"target").expect("valid atom"),
            message: Term::Atom(Atom::from_latin1(b"hello").expect("valid atom")),
            trace_token: None,
        };

        state
            .event_queue
            .push_back(DistEvent::Message(Box::new(msg)));
        assert_eq!(state.messages_received, 0);

        let out = state.drain_event_queue_counted();
        assert_eq!(out.len(), 1, "message must be surfaced to caller");
        assert_eq!(state.messages_received, 1);
    }

    #[test]
    fn lifecycle_queue_overflow_evicts_oldest_event() {
        let (conn, _) = make_connection_pair();
        let mut state = make_state(conn);
        state.drain_lifecycle_events();

        for i in 0..LIFECYCLE_QUEUE_CAPACITY {
            state.push_lifecycle(DistConnectionEvent::BackpressureWarning {
                pending_bytes: i,
                threshold: LIFECYCLE_QUEUE_CAPACITY,
            });
        }
        state.push_lifecycle(DistConnectionEvent::BackpressureWarning {
            pending_bytes: LIFECYCLE_QUEUE_CAPACITY,
            threshold: LIFECYCLE_QUEUE_CAPACITY,
        });

        let lifecycle = state.drain_lifecycle_events();
        assert_eq!(lifecycle.len(), LIFECYCLE_QUEUE_CAPACITY);
        assert!(
            !lifecycle.iter().any(|event| matches!(
                event,
                DistConnectionEvent::BackpressureWarning {
                    pending_bytes: 0,
                    ..
                }
            )),
            "oldest event must be evicted on overflow"
        );
        assert!(
            lifecycle.iter().any(|event| matches!(
                event,
                DistConnectionEvent::BackpressureWarning {
                    pending_bytes: LIFECYCLE_QUEUE_CAPACITY,
                    ..
                }
            )),
            "newest event must be retained on overflow"
        );
    }

    #[test]
    fn tls_next_tick_deadline_returns_none_when_closed_signaled() {
        let (conn, _) = make_connection_pair();
        let mut state = make_state(conn);
        assert!(state.next_tick_deadline().is_some());
        state.signal_closed(crate::NodeDownReason::ConnectionClosed, vec![]);
        assert!(state.next_tick_deadline().is_none());
    }

    #[test]
    fn tls_backpressure_handles_extreme_caps_and_empty_recovery() {
        let (conn, _) = make_connection_pair();
        let mut state = make_state(conn);
        state.drain_lifecycle_events();

        state.max_pending_writes_bytes = usize::MAX;
        state.write_buf.extend_from_slice(b"x");
        state.check_backpressure();
        assert!(!state.backpressure_warned);

        state.max_pending_writes_bytes = 2;
        state.backpressure_warn_pct = 50;
        state.backpressure_recover_pct = 25;
        state.write_buf.extend_from_slice(b"yy");
        state.check_backpressure();
        assert!(state.backpressure_warned);

        state.write_buf.clear();
        state.check_backpressure();
        assert!(!state.backpressure_warned);
    }

    /// Cancelling `flush_tls_write_buf` after a partial TLS write commits the
    /// already-accepted plaintext prefix and resumes cleanly without
    /// duplicating or corrupting bytes on the wire.
    ///
    /// Fail-when-reverted: using `stream.write_all(&state.write_buf)` leaves
    /// `state.write_buf` untouched on cancellation, so the resumed flush
    /// re-transmits the already-accepted prefix and corrupts the stream.
    #[::tokio::test]
    async fn cancelled_flush_tls_write_buf_commits_partial_prefix_and_resumes_cleanly() {
        use std::io;
        use std::pin::Pin;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::task::{Context, Poll};

        use ::tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
        use rustls::pki_types::{PrivateKeyDer, ServerName};
        use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

        use super::flush_tls_write_buf;

        struct ThrottledDuplex {
            inner: ::tokio::io::DuplexStream,
            write_budget: Arc<AtomicUsize>,
        }

        impl AsyncRead for ThrottledDuplex {
            fn poll_read(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                Pin::new(&mut self.inner).poll_read(cx, buf)
            }
        }

        impl AsyncWrite for ThrottledDuplex {
            fn poll_write(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<io::Result<usize>> {
                let budget = self.write_budget.load(Ordering::Acquire);
                if budget == 0 {
                    return Poll::Pending;
                }
                let limit = buf.len().min(budget);
                match Pin::new(&mut self.inner).poll_write(cx, &buf[..limit]) {
                    Poll::Ready(Ok(n)) => {
                        if budget != usize::MAX {
                            self.write_budget.fetch_sub(n, Ordering::AcqRel);
                        }
                        Poll::Ready(Ok(n))
                    }
                    other => other,
                }
            }

            fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                if self.write_budget.load(Ordering::Acquire) == 0 {
                    return Poll::Pending;
                }
                Pin::new(&mut self.inner).poll_flush(cx)
            }

            fn poll_shutdown(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
            ) -> Poll<io::Result<()>> {
                Pin::new(&mut self.inner).poll_shutdown(cx)
            }
        }

        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let cert_der = cert.cert.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(cert.key_pair.serialize_der().into());

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let client_cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();

        let (client_io, server_io) = ::tokio::io::duplex(256 * 1024);
        let write_budget = Arc::new(AtomicUsize::new(usize::MAX));
        let client_throttled = ThrottledDuplex {
            inner: client_io,
            write_budget: Arc::clone(&write_budget),
        };

        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
        let connector = TlsConnector::from(Arc::new(client_cfg));
        let server_name = ServerName::try_from("localhost".to_owned()).unwrap();

        let (client_res, server_res) = ::tokio::join!(
            connector.connect(server_name, client_throttled),
            acceptor.accept(server_io),
        );
        let mut client_tls = TlsStream::Client(client_res.expect("client tls handshake"));
        let mut server_tls = server_res.expect("server tls handshake");

        // Cap rustls's internal send buffer so a 32 KiB write requires multiple
        // `poll_write` calls once the underlying transport becomes backpressured.
        if let TlsStream::Client(ref mut s) = client_tls {
            s.get_mut().1.set_buffer_limit(Some(4096));
        }

        let payload: Vec<u8> = (0u32..(32 * 1024))
            .map(|i| ((i.wrapping_mul(31).wrapping_add(7)) & 0xff) as u8)
            .collect();
        let (conn, _) = make_connection_pair();
        let mut state = make_state(conn);
        state.write_buf.extend_from_slice(&payload);

        // Allow only 1 KiB of encrypted transport output so the first
        // `stream.write` accepts a partial plaintext prefix and the next write
        // parks with `Poll::Pending`.
        write_budget.store(1024, Ordering::Release);
        {
            let fut = flush_tls_write_buf(&mut client_tls, &mut state);
            ::tokio::pin!(fut);
            let mut cx = Context::from_waker(std::task::Waker::noop());
            assert!(
                matches!(fut.as_mut().poll(&mut cx), Poll::Pending),
                "multi-poll TLS flush must park when transport budget exhausts"
            );
        }

        let accepted_before_cancel = payload.len() - state.write_buf.len();
        assert!(
            accepted_before_cancel > 0 && accepted_before_cancel < payload.len(),
            "expected partial plaintext commit before cancellation, got {accepted_before_cancel} / {}",
            payload.len()
        );
        assert_eq!(state.bytes_sent, accepted_before_cancel as u64);

        // Unblock transport and resume the flush; the peer must decrypt the
        // exact original payload with no duplicated or dropped bytes.
        write_budget.store(usize::MAX, Ordering::Release);
        let reader_task = ::tokio::spawn(async move {
            let mut received = Vec::new();
            server_tls
                .read_to_end(&mut received)
                .await
                .expect("server read_to_end");
            received
        });

        flush_tls_write_buf(&mut client_tls, &mut state)
            .await
            .expect("resumed flush_tls_write_buf");
        client_tls.shutdown().await.expect("tls shutdown");

        let received = reader_task.await.expect("reader task");
        assert!(state.write_buf.is_empty());
        assert_eq!(state.bytes_sent, payload.len() as u64);
        assert_eq!(
            received.len(),
            payload.len(),
            "resumed TLS stream length must match original payload without duplication"
        );
        assert_eq!(
            received, payload,
            "resumed TLS payload must match byte-for-byte"
        );
    }
}
