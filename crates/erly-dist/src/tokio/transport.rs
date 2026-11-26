//! Async I/O helpers for the tokio distribution adapter.
//!
//! Holds the post-handshake [`AsyncDistState`] (every field the async I/O
//! loop needs except the transport itself) plus the blocking and
//! non-blocking write-buffer flush helpers used by [`DistConnection`].
//!
//! All helpers are generic over `S: AsyncRead + AsyncWrite + Unpin + Send`,
//! so plain TCP (`S = TcpStream`), TLS (`S = TlsStream<TcpStream>`), an
//! in-memory duplex pipe (`S = tokio::io::DuplexStream`), and any
//! fault-injecting or recording wrapper are interchangeable as the
//! transport. Plain TCP remains the default instantiation via the
//! `DistConnection<S = TcpStream>` default type parameter.
//!
//! [`DistConnection`]: crate::tokio::DistConnection

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ::tokio::io::{AsyncWrite, AsyncWriteExt};
use bytes::{Buf, BytesMut};

use crate::{
    AtomCacheStats, Connection, DFlag, DFlags, DistError, DistEvent, DistMessage, NodeDownReason,
    PeerInfo, PreparedDistFrame, PreparedFrameAdmissionFailure, PreparedFrameAdmissionFailureKind,
    PreparedFrameCommitFailure, TrafficObserver,
};
use erly_symbols::NodeName;

use crate::tokio::error::DistTokioError;
use crate::tokio::events::{DistConnectionEvent, DistConnectionStats};
use crate::tokio::options::ConnectOptions;

pub(crate) const LIFECYCLE_QUEUE_CAPACITY: usize = 4096;

// ---------------------------------------------------------------------------
// AsyncDistState
// ---------------------------------------------------------------------------

/// Post-handshake state for the tokio distribution adapter.
///
/// Holds every field the async I/O loop needs except the transport itself.
/// The transport is some `S: AsyncRead + AsyncWrite + Unpin + Send` and
/// lives in [`DistConnection`].
///
/// [`DistConnection`]: crate::tokio::DistConnection
pub(crate) struct AsyncDistState {
    pub(crate) connection: Option<Connection>,
    pub(crate) peer_info: PeerInfo,
    pub(crate) negotiated_flags: DFlags,
    pub(crate) net_ticktime: Duration,
    /// Divisor from which [`Self::tick_interval`] is derived. Fixed for the
    /// life of the connection: OTP's `set_net_ticktime` changes the ticktime
    /// and explicitly preserves the intensity ("We need to preserve tick
    /// intensity and net tick time needs to be a multiple of tick
    /// intensity...", `net_kernel.erl` `handle_call({new_ticktime,T,TP}, ...)`).
    pub(crate) tick_intensity: u32,
    pub(crate) tick_interval: Duration,
    pub(crate) max_pending_writes_bytes: usize,
    pub(crate) backpressure_warn_pct: u8,
    pub(crate) backpressure_recover_pct: u8,
    pub(crate) last_write_at: Instant,
    pub(crate) last_read_at: Instant,
    /// Instant at which a silent peer is declared not responding.
    ///
    /// Distinct from [`Self::last_read_at`], which is an *observation* (when
    /// bytes last arrived). This is the *decision deadline*, which is a
    /// function of both that observation and the ticktime history: an inbound
    /// read re-arms it to `now + net_ticktime`, and
    /// [`Self::set_net_ticktime`] rescales whatever is left of it rather than
    /// recomputing it from `last_read_at`. The two coincide except after a
    /// live ticktime change; see `set_net_ticktime` for why they must.
    pub(crate) not_responding_at: Instant,
    pub(crate) event_queue: VecDeque<DistEvent>,
    /// Terminal decode error deferred until after earlier events decoded in the
    /// same read have been returned to the caller.
    pub(crate) pending_bad_frame: Option<DistTokioError>,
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
    ///
    /// `BytesMut::advance` consumes successfully written prefixes without
    /// shifting the remaining bytes on every partial socket write.
    pub(crate) write_buf: BytesMut,
    /// One admitted preencoded frame at the FIFO head.
    ///
    /// Its retained chunks are written before `write_buf`. Admission requires
    /// `write_buf` to be empty, so older ordinary output can never be overtaken.
    pub(crate) prepared_write: Option<PreparedDistFrame>,
    /// Read scratch, reused across polls.
    ///
    /// Invariant: empty on entry to every read, and its window never
    /// advances -- `poll_inner` clears it before each read and
    /// [`Self::feed_read_buf`] hands the codec a borrowed slice rather than
    /// splitting a prefix off. See `feed_read_buf` for why that matters.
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
            tick_intensity: options.tick_intensity,
            tick_interval: options.tick_interval(),
            max_pending_writes_bytes: options.max_pending_writes_bytes,
            backpressure_warn_pct: options.backpressure_warn_pct,
            backpressure_recover_pct: options.backpressure_recover_pct,
            last_write_at: now,
            last_read_at: now,
            not_responding_at: crate::tokio::options::saturating_deadline(
                now,
                options.net_ticktime,
            ),
            event_queue: VecDeque::new(),
            pending_bad_frame: None,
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

    pub(crate) fn pending_write_bytes(&self) -> usize {
        self.prepared_write
            .as_ref()
            .map_or(0, PreparedDistFrame::remaining_len)
            + self.write_buf.len()
    }

    pub(crate) fn has_pending_writes(&self) -> bool {
        self.prepared_write.is_some() || !self.write_buf.is_empty()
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

    /// Encode a message and queue its bytes for transmission.
    ///
    /// Returns `Err(WriteBufferFull)` if the buffer would overflow,
    /// `Err(Closed)` if already closed, `Err(EncodeOnSend)` on codec error.
    pub(crate) fn enqueue_message(&mut self, msg: DistMessage) -> Result<(), DistTokioError> {
        if self.closed_signaled {
            return Err(DistTokioError::Closed);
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
            return Err(DistTokioError::WriteBufferFull { pending_bytes });
        }
        if pending_bytes >= self.max_pending_writes_bytes {
            return Err(DistTokioError::WriteBufferFull { pending_bytes });
        }

        let conn = self.connection.as_mut().ok_or(DistTokioError::Closed)?;
        let encoded = conn.send(msg).map_err(DistTokioError::EncodeOnSend)?;
        self.write_buf.extend_from_slice(&encoded);
        self.check_backpressure();
        self.messages_sent += 1;
        Ok(())
    }

    #[allow(clippy::result_large_err)] // Exact frame return must not allocate on refusal.
    pub(crate) fn preflight_prepared_frame(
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

    pub(crate) fn prepared_send_term_budget(
        &self,
        from: &erly_symbols::Pid,
        target: &crate::PreparedDistSendTarget,
        traced: bool,
    ) -> Result<usize, crate::PreparedDistSendFailureKind> {
        let connection = self
            .connection
            .as_ref()
            .ok_or(crate::PreparedDistSendFailureKind::ConnectionClosed)?;
        connection.prepared_send_term_budget(from, target, traced)
    }

    #[allow(clippy::too_many_arguments)] // The fields are the op-29 wire tuple.
    pub(crate) fn prepared_spawn_request_term_budget(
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

    pub(crate) fn prepared_spawn_reply_term_budget(
        &self,
        reply: &crate::PreparedDistSpawnReply,
    ) -> Result<usize, crate::PreparedDistSpawnReplyFailureKind> {
        let connection = self
            .connection
            .as_ref()
            .ok_or(crate::PreparedDistSpawnReplyFailureKind::ConnectionClosed)?;
        connection.prepared_spawn_reply_term_budget(reply)
    }

    pub(crate) fn install_prepared_frame(&mut self, frame: PreparedDistFrame) {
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
    pub(crate) fn admit_prepared_frame(
        &mut self,
        frame: PreparedDistFrame,
    ) -> Result<(), PreparedFrameAdmissionFailure> {
        if let Err(kind) = self.preflight_prepared_frame(&frame) {
            return Err(PreparedFrameAdmissionFailure::new(kind, frame));
        }
        self.install_prepared_frame(frame);
        Ok(())
    }

    #[allow(clippy::result_large_err)] // Exact frame return must not allocate on refusal.
    pub(crate) fn commit_prepared_frame_with<PublicationError>(
        &mut self,
        frame: PreparedDistFrame,
        publish: impl FnOnce() -> Result<(), PublicationError>,
    ) -> Result<(), PreparedFrameCommitFailure<PublicationError>> {
        if let Err(kind) = self.preflight_prepared_frame(&frame) {
            return Err(PreparedFrameCommitFailure::Admission(
                PreparedFrameAdmissionFailure::new(kind, frame),
            ));
        }
        if let Err(error) = publish() {
            return Err(PreparedFrameCommitFailure::Publication { error, frame });
        }
        self.install_prepared_frame(frame);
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
        self.not_responding_at =
            crate::tokio::options::saturating_deadline(self.last_read_at, self.net_ticktime);
        self.last_event_at = Some(self.last_read_at);
        conn.feed_bytes(data)
    }

    /// Feed the first `n` bytes of [`Self::read_buf`] into the codec.
    ///
    /// Exists so the read path never has to split a prefix off the buffer.
    /// `BytesMut::split_to` advances the buffer's window rather than
    /// rewinding it, and `clear` only resets the length -- so a
    /// `clear` / read / `split_to(n)` cycle loses `n` bytes of spare
    /// capacity per poll. Over a run of same-sized frames the 4 KiB scratch
    /// walks down to nothing, issues one degenerate short read against the
    /// last byte or two of capacity, and only then does `BytesMut` reclaim
    /// the allocation and start again. The streaming decoder handles the
    /// resulting fragment, so this was never a correctness fault -- it was
    /// a syscall and a poll round nothing asked for, on a periodic cycle.
    ///
    /// Taking the buffer out for the call is what lets the codec borrow
    /// `&mut self` while the bytes are borrowed; `BytesMut` is three words,
    /// so the move is free and no allocation is involved.
    pub(crate) fn feed_read_buf(&mut self, n: usize) -> Vec<DistEvent> {
        let buf = std::mem::take(&mut self.read_buf);
        let events = self.feed_bytes(&buf[..n]);
        self.read_buf = buf;
        events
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
    /// lifecycle events for each. Returns the caller-visible events.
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

    /// Check if net_ticktime has expired (peer not responding).
    pub(crate) fn is_peer_not_responding(&self) -> bool {
        Instant::now() > self.not_responding_at
    }

    /// Change the net tick time on a live connection.
    ///
    /// Sets `net_ticktime`, re-derives `tick_interval` from the unchanged
    /// `tick_intensity`, and rescales the outstanding not-responding deadline
    /// (see below). The next tick decision -- `should_send_tick`, the read
    /// window in `poll` / `poll_with_timeout` -- reads the new interval.
    ///
    /// ## Why the deadline is rescaled rather than recomputed
    ///
    /// OTP's dead-peer detection is *count*-based, not wall-clock based.
    /// `dist_util:send_tick/2` keeps a `#tick{tick, ticked}` pair and declares
    /// `{error, not_responding}` only when `tick_intensity` consecutive tick
    /// events have fired with no advance in the OS-level read counter. A
    /// ticktime change never touches that counter: `net_kernel`'s
    /// `handle_call({new_ticktime,T,TP}, ...)` only messages the *ticker*
    /// process with a new interval and never notifies the connection owner at
    /// all. So a peer that has missed `k` of `intensity` ticks still gets
    /// `intensity - k` more tick periods -- at the new, possibly much shorter,
    /// period -- before it dies.
    ///
    /// Erly's deadline is the continuous analogue of that counter, so the
    /// faithful translation of "the count survives the change" is "the
    /// *fraction* of the deadline already consumed survives the change":
    /// remaining time scales by `new / old`. Recomputing the deadline as
    /// `last_read_at + new_ticktime` instead would declare an entirely healthy
    /// connection dead the instant a caller shortened the ticktime past its
    /// current silence -- something OTP cannot do, because it would take
    /// `intensity` fresh tick events to get there.
    ///
    /// The rounding OTP applies (a new ticktime is rounded *up* to a multiple
    /// of the intensity) is deliberately not applied here: OTP needs it
    /// because `NT div I` must be exact in integer milliseconds and because
    /// its deadline is `I` ticks of `NT div I`, whereas erly stores the
    /// requested `net_ticktime` and compares against it directly. A caller
    /// implementing OTP's `set_net_ticktime/2` transition protocol (the
    /// `#tick_change{}` state machine, the aux ticker, `{ongoing_change_to,
    /// T}`) rounds before calling here.
    ///
    /// # Errors
    ///
    /// Returns [`DistTokioError::InvalidConfig`] when
    /// `net_ticktime / tick_intensity` would be under 1 ms, which would make
    /// every poll iteration tick. This is the same predicate
    /// `ConnectOptions::validate` applies at connect time and mirrors OTP's
    /// floor (`net_kernel.erl` clamps `T < I` to `{I, 1}`: "Max 1 tick per
    /// millisecond implies that minimum net tick time equals intensity").
    /// The connection is left completely unchanged when this fires.
    pub(crate) fn set_net_ticktime(
        &mut self,
        net_ticktime: Duration,
    ) -> Result<(), DistTokioError> {
        self.set_tick_configuration(net_ticktime, self.tick_intensity)
    }

    /// Apply the coordinator's admitted tick configuration between polls.
    pub(crate) fn set_tick_configuration(
        &mut self,
        net_ticktime: Duration,
        tick_intensity: u32,
    ) -> Result<(), DistTokioError> {
        if !(4..=1000).contains(&tick_intensity) {
            return Err(DistTokioError::InvalidConfig {
                reason: "tick_intensity must be in the range 4..=1000 per dist_util.erl",
            });
        }
        let tick_interval = net_ticktime / tick_intensity;
        if tick_interval < Duration::from_millis(1) {
            return Err(DistTokioError::InvalidConfig {
                reason: "net_ticktime / tick_intensity must be at least 1ms; \
                         increase net_ticktime or decrease tick_intensity",
            });
        }

        let now = Instant::now();
        if !crate::tokio::options::is_representable_deadline(now, net_ticktime) {
            return Err(DistTokioError::InvalidConfig {
                reason: "net_ticktime is too large to represent as a deadline instant",
            });
        }
        let remaining = self.not_responding_at.saturating_duration_since(now);
        let rescaled = rescale(remaining, self.net_ticktime, net_ticktime);
        let Some(not_responding_at) = now.checked_add(rescaled) else {
            return Err(DistTokioError::InvalidConfig {
                reason: "net_ticktime is too large to represent as a deadline instant",
            });
        };
        self.not_responding_at = not_responding_at;
        self.net_ticktime = net_ticktime;
        self.tick_intensity = tick_intensity;
        self.tick_interval = tick_interval;
        Ok(())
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
    /// The same eligible deadline is exposed to the owning drive loop so it
    /// can wake before making this periodic decision.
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

    /// Queue OTP's transition auxiliary tick without touching the socket.
    ///
    /// `dist_util:send_aux_tick/2` skips a visible peer only while it already
    /// has pending output. Hidden peers always receive the auxiliary tick,
    /// including while their output queue is backpressured.
    pub(crate) fn enqueue_aux_tick(&mut self) -> Result<bool, DistTokioError> {
        if !self.peer_is_hidden() && self.has_pending_writes() {
            return Ok(false);
        }
        self.enqueue_tick()?;
        Ok(true)
    }
}

/// Scale `remaining` from an `old` net tick time onto a `new` one, preserving
/// the fraction of the deadline already consumed.
///
/// The continuous analogue of OTP carrying its `#tick{}` missed-tick count
/// across a ticktime change; see [`AsyncDistState::set_net_ticktime`] for the
/// derivation. The blocking sibling carries the same six lines in
/// `crate::blocking::driver`; they are peers, neither depends on the
/// other, and neither crate's public surface is the right home for tick
/// arithmetic that the TLS adapters will eventually want too.
///
/// `old` is never zero: every constructor path validates
/// `net_ticktime / tick_intensity >= 1ms` with `tick_intensity >= 4`.
/// `remaining <= old` by construction (the deadline is only ever set to
/// `now + net_ticktime` and then counts down), so the result never exceeds
/// `new` -- which is what the `min` both enforces and, on the u128 overflow
/// arm, saturates to.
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
// Async I/O helpers generic over the stream type
// ---------------------------------------------------------------------------

fn scale_backpressure_pct(cap: usize, pct: u8) -> usize {
    let pct = usize::from(pct);
    (cap / 100) * pct + ((cap % 100) * pct) / 100
}

/// Flush the state's write buffer to the stream, returning only when every
/// byte has landed or an error occurs.
///
/// Advances `state.write_buf` and write accounting immediately after every
/// accepted write chunk so dropping the future mid-flush never leaves
/// already-accepted bytes queued in the adapter buffer. On failure the caller
/// receives the typed `DistTokioError::Write(io::Error)` and is expected to
/// map it to `Closed` and `SendNetTickFailed` as appropriate.
pub(crate) async fn flush_write_buf<S>(
    stream: &mut S,
    state: &mut AsyncDistState,
) -> Result<(), DistTokioError>
where
    S: AsyncWrite + Unpin,
{
    debug_assert!(
        state.prepared_write.is_none(),
        "blocking flush is not used for a bounded prepared frame"
    );
    while !state.write_buf.is_empty() {
        match stream.write(&state.write_buf).await {
            Ok(0) => {
                return Err(DistTokioError::Write(std::io::Error::new(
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
            Err(e) => return Err(DistTokioError::Write(e)),
        }
    }
    Ok(())
}

/// NON-BLOCKING partial flush of the write buffer: push as many pending bytes to
/// the socket as it will accept RIGHT NOW, leaving the rest queued. Returns the
/// number of bytes actually flushed (`0` if the socket is not writable).
///
/// The accumulating-producer counterpart of [`flush_write_buf`]: where that
/// awaits until EVERY byte lands (so a slow peer stalls the sending task), this
/// never awaits; it drives a single `poll_write` (with a no-op waker) per call
/// until the stream returns `Pending` (treated as `WouldBlock`) or the buffer
/// empties, then returns. The residual bytes stay in `write_buf` and accumulate
/// across calls, which is exactly what a `+zdbbl`-style back-pressure watermark
/// on `pending_write_bytes` needs: a slow peer's buffer grows across sends
/// instead of blocking the caller.
///
/// Only the flushed prefix is removed from `write_buf`; `bytes_sent` /
/// `last_write_at` / backpressure lifecycle are updated for the flushed amount.
/// A real socket error (anything other than `WouldBlock` / `Pending`) is
/// returned as [`DistTokioError::Write`]; the caller maps it to a close as with
/// [`flush_write_buf`].
pub(crate) fn try_flush_write_buf<S>(
    stream: &mut S,
    state: &mut AsyncDistState,
) -> Result<usize, DistTokioError>
where
    S: AsyncWrite + Unpin,
{
    if let Some(frame) = state.prepared_write.as_mut() {
        use std::pin::Pin;
        use std::task::{Context, Poll, Waker};

        const PREPARED_WRITE_QUANTUM: usize = 64 * 1024;

        let mut cx = Context::from_waker(Waker::noop());
        let front = frame.front_chunk();
        let offered = &front[..front.len().min(PREPARED_WRITE_QUANTUM)];
        let written = match Pin::new(&mut *stream).poll_write(&mut cx, offered) {
            Poll::Ready(Ok(n)) => n,
            Poll::Pending => 0,
            Poll::Ready(Err(error)) => return Err(DistTokioError::Write(error)),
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
    if state.write_buf.is_empty() {
        return Ok(0);
    }
    // A no-op waker: we poll the AsyncWrite method once and interpret
    // `Pending` as "socket not writable right now". No task is registered for
    // wakeup; the serve loop re-drives this each cycle. This is the same
    // pattern the TLS sibling uses for its non-blocking flush.
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};
    let mut cx = Context::from_waker(Waker::noop());

    let total = state.write_buf.len();
    let mut flushed = 0usize;
    let mut write_err = None;
    while flushed < total {
        match Pin::new(&mut *stream).poll_write(&mut cx, &state.write_buf[flushed..]) {
            // A successful zero-length write is not expected; treat it as
            // "socket not accepting more" to avoid spinning.
            Poll::Ready(Ok(0)) => break,
            Poll::Ready(Ok(n)) => flushed += n,
            // Pending = WouldBlock for a no-op waker; the socket is not
            // accepting more bytes right now. Stop and leave the residual queued.
            Poll::Pending => break,
            Poll::Ready(Err(e)) => {
                write_err = Some(e);
                break;
            }
        }
    }
    if flushed > 0 {
        state.write_buf.advance(flushed);
        state.bytes_sent += flushed as u64;
        state.last_write_at = Instant::now();
        state.check_backpressure();
    }
    if let Some(e) = write_err {
        return Err(DistTokioError::Write(e));
    }
    Ok(flushed)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::io;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use super::{flush_write_buf, try_flush_write_buf};
    use crate::tokio::{DistConnectionEvent, DistTokioError};
    use crate::{
        DFlag, DFlags, Framing, Handshake, HandshakeEvent, HandshakeIdentity, HandshakeRole,
        PeerInfo, PreencodedEtfTerm, PreparedDistSend, PreparedDistSendTarget,
        PreparedFrameAdmissionFailureKind, PreparedFrameCommitFailure,
    };
    use ::tokio::io::AsyncWrite;
    use ::tokio::net::{TcpListener, TcpStream};
    use erly_etf::{Term, encode_term};
    use erly_symbols::{Atom, NodeName, Pid};

    use super::AsyncDistState;
    use crate::tokio::options::ConnectOptions;

    /// Run a sans-io initiator+acceptor handshake to completion and return the
    /// `Connection` for the initiator side. Used to build a real `AsyncDistState`
    /// without needing a live network.
    fn make_connection() -> crate::Connection {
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

    struct OneChunkPerPoll {
        written: Vec<u8>,
        chunk_len: usize,
        ready: bool,
    }

    fn prepared_frame(state: &AsyncDistState, payload_len: usize) -> crate::PreparedDistFrame {
        let node = Atom::known("initiator@127.0.0.1");
        let from = Pid::new(node.clone(), 7, 0, 1);
        let mut body = Vec::new();
        encode_term(&Term::Binary(vec![0xa5; payload_len]), &mut body);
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
    fn prepared_admission_preserves_busy_source_and_flushes_one_quantum() {
        let mut state = make_state_with_flags(DFlags::default());
        state.write_buf.extend_from_slice(&[0xff]);
        let frame = prepared_frame(&state, 128 * 1024);
        let failure = state
            .admit_prepared_frame(frame)
            .expect_err("older output blocks admission");
        let (kind, frame) = failure.into_parts();
        assert_eq!(
            kind,
            PreparedFrameAdmissionFailureKind::QueueBusy { pending_bytes: 1 }
        );
        state.write_buf.clear();
        let frame_len = frame.remaining_len();
        state
            .admit_prepared_frame(frame)
            .expect("returned frame admits after drain");

        let mut writer = OneChunkPerPoll {
            written: Vec::new(),
            chunk_len: usize::MAX,
            ready: true,
        };
        let prefix = super::try_flush_write_buf(&mut writer, &mut state).expect("prefix write");
        assert!(
            prefix < 64 * 1024,
            "first retained control chunk is bounded"
        );
        writer.ready = true;
        let payload = super::try_flush_write_buf(&mut writer, &mut state).expect("payload write");
        assert_eq!(
            payload,
            64 * 1024,
            "one drive cannot drain the whole payload"
        );
        assert_eq!(state.pending_write_bytes(), frame_len - prefix - payload);
        assert!(state.prepared_write.is_some(), "FIFO head remains durable");
    }

    #[test]
    fn prepared_spawn_token_alone_crosses_the_original_frame_limit() {
        use crate::{
            PreparedDistSpawnReply, PreparedDistSpawnRequest, SpawnReplyFlags, SpawnResult,
        };
        use erly_symbols::Ref;

        let node = Atom::known("initiator@127.0.0.1");
        let from = Pid::new(node.clone(), 7, 0, 1);
        let reference = Ref::new(node, 1, &[41]).expect("request ref");
        let flags = DFlags::default().set(DFlag::Spawn);
        let token = Term::Tuple(vec![
            Term::SmallInteger(3),
            Term::SmallInteger(37),
            Term::SmallInteger(43),
            Term::Pid(from.clone()),
            Term::SmallInteger(7),
        ]);
        let encode = |term: &Term| {
            let mut bytes = Vec::new();
            encode_term(term, &mut bytes);
            PreencodedEtfTerm::try_from_chunks(vec![bytes.into_boxed_slice()])
                .expect("non-empty encoded term")
        };
        for reply in [false, true] {
            let mut state = make_state_with_flags(flags);
            state.connection = Some(crate::Connection::establish(flags, 1, 1));
            let connection = state.connection.as_ref().expect("original connection");
            let make_frame = |traced: bool| {
                if reply {
                    let source = PreparedDistSpawnReply::new(
                        reference.clone(),
                        from.clone(),
                        SpawnReplyFlags::from_raw(0),
                        SpawnResult::Error(Atom::known("badopt")),
                    );
                    connection
                        .prepare_preencoded_spawn_reply(if traced {
                            source.with_trace_token(encode(&token))
                        } else {
                            source
                        })
                        .expect("prepared reply")
                } else {
                    let source = PreparedDistSpawnRequest::new(
                        reference.clone(),
                        from.clone(),
                        from.clone(),
                        Atom::known("worker"),
                        Atom::known("start"),
                        0,
                        encode(&Term::Nil),
                        encode(&Term::Nil),
                    );
                    connection
                        .prepare_preencoded_spawn_request(if traced {
                            source.with_trace_token(encode(&token))
                        } else {
                            source
                        })
                        .expect("prepared request")
                }
            };
            let untraced = make_frame(false);
            let traced = make_frame(true);
            let expected = traced
                .chunks()
                .flat_map(|chunk| chunk.iter().copied())
                .collect::<Vec<_>>();
            state.max_pending_writes_bytes = untraced.remaining_len();
            if reply {
                let source = PreparedDistSpawnReply::new(
                    reference.clone(),
                    from.clone(),
                    SpawnReplyFlags::from_raw(0),
                    SpawnResult::Error(Atom::known("badopt")),
                );
                assert!(state.prepared_spawn_reply_term_budget(&source).is_ok());
            }
            assert!(traced.remaining_len() > state.max_pending_writes_bytes);
            state
                .admit_prepared_frame(traced)
                .expect("over-watermark prepared frame admits on an empty queue");
            assert_eq!(state.pending_write_bytes(), expected.len());
            // Older queued output blocks subsequent prepared admission.
            let (kind, _returned) = state
                .admit_prepared_frame(untraced)
                .expect_err("busy queue rejects subsequent prepared frame")
                .into_parts();
            assert_eq!(
                kind,
                PreparedFrameAdmissionFailureKind::QueueBusy {
                    pending_bytes: expected.len(),
                }
            );
        }
    }

    #[test]
    fn prepared_admission_rejects_foreign_connection_and_returns_exact_frame() {
        let mut owner = make_state_with_flags(DFlags::default());
        let mut foreign = make_state_with_flags(DFlags::default());
        let frame = prepared_frame(&foreign, 64);
        let failure = owner
            .admit_prepared_frame(frame)
            .expect_err("foreign connection cannot admit prepared frame");
        let (kind, frame) = failure.into_parts();
        assert_eq!(kind, PreparedFrameAdmissionFailureKind::ForeignConnection);
        foreign
            .admit_prepared_frame(frame)
            .expect("exact owner admits returned frame");
    }

    #[test]
    fn prepared_publication_runs_once_after_preflight_and_before_install() {
        let mut state = make_state_with_flags(DFlags::default());
        state.write_buf.extend_from_slice(&[0xff]);
        let frame = prepared_frame(&state, 64);
        let mut calls = 0;
        let failure = state
            .commit_prepared_frame_with(frame, || {
                calls += 1;
                Ok::<(), u8>(())
            })
            .expect_err("older output blocks publication");
        assert_eq!(calls, 0);
        let PreparedFrameCommitFailure::Admission(failure) = failure else {
            panic!("busy output is an admission failure");
        };
        let (_, frame) = failure.into_parts();
        state.write_buf.clear();
        let failure = state
            .commit_prepared_frame_with(frame, || {
                calls += 1;
                Err::<(), _>(7_u8)
            })
            .expect_err("publication rejection returns the frame");
        assert_eq!(calls, 1);
        let PreparedFrameCommitFailure::Publication { error: 7, frame } = failure else {
            panic!("caller rejection retains its exact frame");
        };
        assert!(state.prepared_write.is_none());
        state
            .commit_prepared_frame_with(frame, || {
                calls += 1;
                Ok::<(), u8>(())
            })
            .expect("returned frame publishes and installs");
        assert_eq!(calls, 2);
        assert!(state.prepared_write.is_some());
    }

    struct PanickingPreparedObserver;

    impl crate::TrafficObserver for PanickingPreparedObserver {
        fn on_inbound(&self, _bytes: &[u8], _event: &crate::DistEvent) {}

        fn on_outbound(&self, _bytes: &[u8], _message: &crate::DistMessage) {}

        fn on_outbound_prepared(&self, _frame: &crate::PreparedDistFrame) {
            panic!("hostile prepared observer");
        }
    }

    #[test]
    fn prepared_observer_panic_is_contained_after_install() {
        let mut state = make_state_with_flags(DFlags::default());
        state
            .connection
            .as_mut()
            .expect("live connection")
            .set_traffic_observer(Arc::new(PanickingPreparedObserver));
        let frame = prepared_frame(&state, 64);
        state
            .commit_prepared_frame_with(frame, || Ok::<(), ()>(()))
            .expect("observer panic cannot reopen publication");
        assert!(state.prepared_write.is_some());
        assert_eq!(state.messages_sent, 1);
    }

    impl AsyncWrite for OneChunkPerPoll {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if !self.ready {
                self.ready = true;
                return Poll::Pending;
            }

            self.ready = false;
            let len = buf.len().min(self.chunk_len);
            self.written.extend_from_slice(&buf[..len]);
            Poll::Ready(Ok(len))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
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
        state.write_buf.extend_from_slice(&[0xff]);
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
        state.write_buf.extend_from_slice(&[0xff]);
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

    #[test]
    fn auxiliary_tick_matches_otp_visibility_and_pending_output_rules() {
        let mut visible = make_state_with_flags(DFlags::default().set(DFlag::Published));
        assert!(visible.enqueue_aux_tick().expect("idle visible aux tick"));
        assert_eq!(visible.write_buf.len(), 4);
        assert!(!visible.enqueue_aux_tick().expect("busy visible skip"));
        assert_eq!(visible.write_buf.len(), 4);

        let mut hidden = make_state_with_flags(DFlags::default());
        hidden.write_buf.extend_from_slice(&[0xff]);
        assert!(hidden.enqueue_aux_tick().expect("busy hidden aux tick"));
        assert_eq!(hidden.write_buf.len(), 5);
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

    // -----------------------------------------------------------------------
    // Live net-ticktime changes (`set_net_ticktime`)
    // -----------------------------------------------------------------------

    #[test]
    fn periodic_tick_deadline_retains_phase_and_actual_traffic_eligibility() {
        let mut state = make_state_with_flags(DFlags::default().set(crate::DFlag::Published));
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
        let mut state = make_state_with_flags(DFlags::default().set(DFlag::Published));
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
        ] {
            assert!(matches!(
                state.set_tick_configuration(time, intensity),
                Err(crate::tokio::DistTokioError::InvalidConfig { .. })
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
        state
            .set_net_ticktime(Duration::from_secs(10))
            .expect("change only the time");
        assert_eq!(state.tick_intensity, 100);
        assert_eq!(state.tick_interval, Duration::from_millis(100));
    }

    /// A ticktime change is honoured by the very next tick decision: a gap
    /// that was under the old interval is over the new one, and lengthening
    /// puts the same connection back under its interval.
    ///
    /// This is the whole point of the setter -- the interval used to be
    /// stamped at connect time and immutable for the life of the connection,
    /// so OTP's `set_net_ticktime` could not be implemented on top of it at
    /// all. Asserting on `should_send_tick` rather than on an observed tick
    /// keeps the test free of any wall-clock race: the decision function is
    /// what `poll_inner` consults.
    ///
    /// Fail-when-reverted: leave `tick_interval` untouched in
    /// `set_net_ticktime` and the middle assertion fires.
    #[test]
    fn set_net_ticktime_moves_the_tick_decision_onto_the_new_cadence() {
        let mut state = make_state_with_flags(DFlags::default().set(DFlag::Published));
        assert_eq!(
            state.tick_interval,
            Duration::from_secs(15),
            "precondition: 60 s / intensity 4"
        );

        // Six seconds of silence: inside the old 15 s interval, past a 5 s one.
        state.last_write_at = Instant::now() - Duration::from_secs(6);
        assert!(
            !state.should_send_tick(),
            "6 s is not yet a tick at the 15 s interval"
        );

        state
            .set_net_ticktime(Duration::from_secs(20))
            .expect("20 s / 4 = a 5 s interval, well over the 1 ms floor");
        assert_eq!(state.tick_interval, Duration::from_secs(5));
        assert!(
            state.should_send_tick(),
            "the same 6 s gap must be an overdue tick once the interval is 5 s: the poll \
             loop's tick decision has to read the NEW cadence, not the one stamped at connect"
        );

        state
            .set_net_ticktime(Duration::from_secs(60))
            .expect("back to the default");
        assert!(
            !state.should_send_tick(),
            "lengthening must put the same 6 s gap back inside the interval"
        );
    }

    /// Shortening the ticktime rescales the outstanding not-responding
    /// deadline instead of recomputing it, so a healthy-but-quiet connection
    /// is never declared dead on the spot.
    ///
    /// OTP counts consecutive missed ticks in the connection process
    /// (`dist_util:send_tick/2`'s `#tick{tick, ticked}`) and a ticktime change
    /// never touches that count -- `net_kernel` messages only the ticker. A
    /// peer that has missed half its ticks still gets the other half, at the
    /// new period. Preserving the consumed *fraction* is the continuous
    /// analogue.
    ///
    /// Fail-when-reverted: recompute the deadline as
    /// `last_read_at + net_ticktime` (or leave `is_peer_not_responding`
    /// comparing `last_read_at.elapsed()` against `net_ticktime`) and the
    /// connection reads as dead the instant the ticktime drops under its
    /// current silence.
    #[test]
    fn shortening_the_ticktime_rescales_the_deadline_instead_of_killing_the_peer() {
        let mut state = make_state_with_flags(DFlags::default().set(DFlag::Published));

        // Half of the 60 s deadline consumed: the peer last spoke 30 s ago.
        state.not_responding_at = Instant::now() + Duration::from_secs(30);
        assert!(!state.is_peer_not_responding(), "precondition: alive");

        state
            .set_net_ticktime(Duration::from_secs(20))
            .expect("valid");
        assert!(
            !state.is_peer_not_responding(),
            "30 s of silence is already past a 20 s ticktime, so a naive recompute would kill \
             this connection the moment the ticktime dropped -- which OTP cannot do"
        );
        let left = state
            .not_responding_at
            .saturating_duration_since(Instant::now());
        assert!(
            left > Duration::from_secs(9) && left <= Duration::from_secs(10),
            "half the deadline was consumed, so half of the NEW 20 s ticktime must remain; \
             got {left:?}"
        );

        // Lengthening scales the same way, off the already-rescaled remainder.
        state
            .set_net_ticktime(Duration::from_secs(60))
            .expect("valid");
        let left = state
            .not_responding_at
            .saturating_duration_since(Instant::now());
        assert!(
            left > Duration::from_secs(29) && left <= Duration::from_secs(30),
            "half of a 60 s ticktime must remain after lengthening back; got {left:?}"
        );
    }

    /// A ticktime that would drive the interval under 1 ms is refused and
    /// leaves every field untouched.
    ///
    /// OTP applies the same floor from the other direction: a requested
    /// ticktime below the intensity is clamped to `{I, 1}` -- "Max 1 tick per
    /// millisecond implies that minimum net tick time equals intensity"
    /// (`net_kernel.erl`, `handle_call({new_ticktime,T,TP}, ...)`). Erly
    /// refuses rather than clamps because the caller implementing
    /// `set_net_ticktime/2` needs to know its request was not honoured.
    #[test]
    fn set_net_ticktime_rejects_a_sub_millisecond_interval_and_changes_nothing() {
        let mut state = make_state_with_flags(DFlags::default().set(DFlag::Published));
        let ticktime = state.net_ticktime;
        let interval = state.tick_interval;
        let deadline = state.not_responding_at;

        let err = state
            .set_net_ticktime(Duration::from_millis(3))
            .expect_err("3 ms over intensity 4 is 750 us per tick");
        assert!(
            matches!(
                err,
                crate::tokio::error::DistTokioError::InvalidConfig { .. }
            ),
            "expected InvalidConfig, got {err:?}"
        );
        assert_eq!(state.net_ticktime, ticktime, "ticktime must be untouched");
        assert_eq!(state.tick_interval, interval, "interval must be untouched");
        assert_eq!(
            state.not_responding_at, deadline,
            "the deadline must not be rescaled by a refused change"
        );
    }

    #[test]
    fn set_tick_configuration_rejects_unrepresentable_net_ticktime_and_feed_bytes_saturates() {
        let mut state = make_state_with_flags(DFlags::default().set(DFlag::Published));
        let before = (
            state.net_ticktime,
            state.tick_intensity,
            state.tick_interval,
            state.not_responding_at,
        );

        let err = state
            .set_tick_configuration(Duration::MAX, 4)
            .expect_err("Duration::MAX net_ticktime must be rejected");
        assert!(
            matches!(
                err,
                crate::tokio::error::DistTokioError::InvalidConfig { .. }
            ),
            "expected InvalidConfig, got {err:?}"
        );
        assert_eq!(
            (
                state.net_ticktime,
                state.tick_intensity,
                state.tick_interval,
                state.not_responding_at,
            ),
            before
        );

        // Even if clock advancement pushes a near-ceiling ticktime past the
        // platform Instant ceiling, `feed_bytes` must saturate instead of panicking.
        state.net_ticktime = Duration::MAX;
        let _ = state.feed_bytes(&[]);
        assert!(state.not_responding_at >= state.last_read_at);
    }

    // -----------------------------------------------------------------------
    // Non-blocking accumulating flush (`try_flush_write_buf`)
    // -----------------------------------------------------------------------

    /// A non-blocking flush on a writable socket moves the queued bytes onto the
    /// wire, empties `write_buf`, and advances `bytes_sent`: the accumulating
    /// producer's drain step. An empty buffer flushes nothing (`Ok(0)`).
    #[::tokio::test]
    async fn try_flush_moves_available_bytes_and_drains_the_buffer() {
        use ::tokio::io::AsyncReadExt;
        use ::tokio::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let mut client = TcpStream::connect(addr).await.expect("connect");
        let (mut server, _) = listener.accept().await.expect("accept");

        let mut state = make_state_with_flags(DFlags::default());

        // Empty buffer: nothing to flush.
        assert_eq!(
            super::try_flush_write_buf(&mut client, &mut state).expect("empty flush ok"),
            0
        );

        // Queue known bytes (bypassing the codec: this exercises the flush, not
        // the encoder) and flush them non-blockingly.
        let payload = [0xDE, 0xAD, 0xBE, 0xEF, 0x42];
        state.write_buf.extend_from_slice(&payload);
        let sent_before = state.bytes_sent;

        let flushed = super::try_flush_write_buf(&mut client, &mut state).expect("flush ok");
        assert_eq!(flushed, payload.len(), "all queued bytes flushed");
        assert!(state.write_buf.is_empty(), "buffer drained after flush");
        assert_eq!(
            state.bytes_sent,
            sent_before + payload.len() as u64,
            "bytes_sent advanced by the flushed amount"
        );

        // The bytes really landed on the peer.
        let mut got = [0u8; 5];
        server.read_exact(&mut got).await.expect("read");
        assert_eq!(got, payload, "peer received exactly the queued bytes");
    }

    #[test]
    fn repeated_partial_flushes_preserve_the_exact_unwritten_suffix() {
        let payload = (0_u8..17).collect::<Vec<_>>();
        let mut state = make_state_with_flags(DFlags::default());
        state.write_buf.extend_from_slice(&payload);
        let mut writer = OneChunkPerPoll {
            written: Vec::new(),
            chunk_len: 3,
            ready: true,
        };

        let mut consumed = 0;
        while !state.write_buf.is_empty() {
            let flushed =
                super::try_flush_write_buf(&mut writer, &mut state).expect("partial flush");
            assert!(flushed > 0);
            consumed += flushed;
            assert_eq!(&state.write_buf[..], &payload[consumed..]);
        }

        assert_eq!(writer.written, payload);
        assert_eq!(state.bytes_sent, payload.len() as u64);
    }

    /// A non-blocking flush against a peer that has stopped reading eventually
    /// returns `Ok(0)` (the socket buffer filled -> `WouldBlock`) rather than
    /// blocking, leaving the residual bytes queued: the property a `+zdbbl`
    /// accumulating watermark relies on: a slow peer's buffer GROWS instead of
    /// stalling the caller.
    #[::tokio::test]
    async fn try_flush_is_nonblocking_and_accumulates_on_a_stalled_peer() {
        use ::tokio::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let mut client = TcpStream::connect(addr).await.expect("connect");
        // Accept but NEVER read: the peer's receive window fills, then our send
        // buffer fills, so `poll_write` (with no-op waker) returns `Pending`.
        let (_server, _) = listener.accept().await.expect("accept");

        let mut state = make_state_with_flags(DFlags::default());

        // Push far more than any socket buffer will absorb without a reader,
        // one chunk per iteration, until a flush makes no progress (Ok(0)).
        let mut stalled = false;
        for _ in 0..4096 {
            // Refill a 64 KiB chunk to flush.
            state
                .write_buf
                .extend(std::iter::repeat_n(0xA5u8, 64 * 1024));
            let queued = state.write_buf.len();
            let flushed = super::try_flush_write_buf(&mut client, &mut state).expect("flush ok");
            // Never blocks: it returns promptly with however much fit.
            assert!(flushed <= queued);
            if flushed == 0 {
                // The socket buffer is full: the flush made no progress and the
                // bytes remain queued (accumulated), proving non-blocking
                // back-pressure rather than a stall.
                assert!(!state.write_buf.is_empty(), "residual bytes stay queued");
                stalled = true;
                break;
            }
        }
        assert!(
            stalled,
            "a never-reading peer must eventually make try_flush report Ok(0) (WouldBlock), \
             leaving bytes accumulated -- not block"
        );
    }

    /// `poll_inner` must NOT block on a never-reading peer that holds a saturated
    /// socket + residual write buffer: its pre-read residual flush is
    /// NON-BLOCKING, so the poll returns promptly (leaving the residual queued)
    /// instead of parking forever in `write_all`.
    ///
    /// This is the property the shared multi-peer serve loop depends on: the
    /// coordinator drives every peer's poll concurrently via `futures::join_all`,
    /// which completes only when EVERY peer's future is ready. If one peer's poll
    /// blocks on its write, the whole loop wedges and hides traffic on every
    /// other peer. Backpressure belongs on the write side (residual stays queued,
    /// the sender is suspended via `+zdbbl`), never as a serve-loop stall.
    ///
    /// Fail-when-reverted: restore the blocking `flush_write_buf(...).await` in
    /// `poll_inner` and this test hangs -> the 5 s guard trips it to a failure.
    #[::tokio::test]
    async fn poll_inner_is_nonblocking_on_a_stalled_peer_with_residual() {
        use ::tokio::net::{TcpListener, TcpStream};

        use crate::tokio::connection::DistConnection;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let client = TcpStream::connect(addr).await.expect("connect");
        // Accept but NEVER read: the peer's receive window fills, then our send
        // buffer fills -- exactly a stuck dist peer that stopped reading.
        let (_server, _) = listener.accept().await.expect("accept");

        let state = make_state_with_flags(DFlags::default());
        let mut conn = DistConnection {
            socket: Some(client),
            state,
        };

        // Saturate the socket so a genuine residual stays queued.
        let mut residual_present = false;
        for _ in 0..4096 {
            conn.state
                .write_buf
                .extend(std::iter::repeat_n(0xA5u8, 64 * 1024));
            let flushed = conn.try_flush().expect("try_flush ok");
            if flushed == 0 {
                residual_present = true;
                break;
            }
        }
        assert!(
            residual_present && !conn.state.write_buf.is_empty(),
            "precondition: the stalled peer must hold a residual write buffer"
        );

        // poll_inner with a short read window must RETURN PROMPTLY despite the
        // residual. A blocking `write_all` residual flush would hang here forever
        // (the peer never reads); the 5 s guard converts a regression into a
        // failure instead of a hung test.
        let events = ::tokio::time::timeout(
            Duration::from_secs(5),
            conn.poll_with_timeout(Duration::from_millis(50)),
        )
        .await
        .expect(
            "poll must return promptly -- the residual flush must be NON-BLOCKING, not park in \
             write_all on a never-reading peer",
        )
        .expect("poll must not error on a merely-stalled (WouldBlock) socket");

        assert!(
            events.is_empty(),
            "a quiet stalled peer yields no inbound events this slice"
        );
        // The undrained residual remains queued (backpressure), not dropped.
        assert!(
            !conn.state.write_buf.is_empty(),
            "the residual must stay queued after a non-blocking poll (backpressure, not loss)"
        );
    }

    /// `health_check` refuses once the write buffer has reached the cap, and
    /// the periodic tick path does not.
    ///
    /// The two halves are the whole point. `health_check` ticks on demand and
    /// has no OTP analogue, so without a watermark it grows the buffer four
    /// bytes at a time, without bound, against a peer that stopped reading.
    /// The periodic path must NOT refuse: `should_send_tick` clause 3 ticks a
    /// hidden peer that has pending writes (`dist_util.erl:1235-1236`,
    /// `need_to_tick(hidden, 0, _, _) -> true`), and `poll_inner` propagates
    /// an enqueue error before it reads -- so a watermark inside
    /// `enqueue_tick` would convert backpressure into a `poll` error and
    /// discard inbound events.
    ///
    /// Fail-when-reverted: drop the check in `health_check` and the first
    /// assertion fails; move it into `enqueue_tick` and the second does.
    #[::tokio::test]
    async fn health_check_honours_the_watermark_but_the_periodic_tick_does_not() {
        use ::tokio::io::duplex;

        use crate::tokio::connection::DistConnection;

        let (near, _far) = duplex(64 * 1024);
        let mut state = make_state_with_flags(DFlags::default().set(DFlag::Published));
        state.max_pending_writes_bytes = 128;
        // At the cap, not over it: the pre-append predicate is `>=`.
        state
            .write_buf
            .extend(std::iter::repeat_n(0xA5u8, state.max_pending_writes_bytes));

        let mut conn = DistConnection {
            socket: Some(near),
            state,
        };

        let err = conn
            .health_check()
            .await
            .expect_err("health_check must refuse once the buffer has reached the cap");
        assert!(
            matches!(
                err,
                crate::tokio::error::DistTokioError::WriteBufferFull { pending_bytes } if pending_bytes == 128
            ),
            "expected WriteBufferFull reporting the actually-queued count, got {err:?}"
        );

        // The periodic path still ticks a hidden peer over the cap. Clause 3
        // requires a hidden peer with nothing read since the last tick.
        let mut hidden = make_state_with_flags(DFlags::default());
        hidden.max_pending_writes_bytes = 128;
        hidden
            .write_buf
            .extend(std::iter::repeat_n(0xA5u8, hidden.max_pending_writes_bytes));
        assert!(
            hidden.should_send_tick(),
            "precondition: a hidden peer with pending writes and no reads must want a tick"
        );
        let before = hidden.write_buf.len();
        hidden
            .enqueue_tick()
            .expect("the periodic tick must not be refused by the watermark");
        assert!(
            hidden.write_buf.len() > before,
            "the tick must actually be queued"
        );
    }

    /// Build a `DistConnection` pair over a real loopback socket: the returned
    /// connection reads, the returned `TcpStream` writes.
    async fn loopback_receiver() -> (
        crate::tokio::connection::DistConnection<TcpStream>,
        TcpStream,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let receiver_sock = TcpStream::connect(addr).await.expect("connect");
        let (sender_sock, _) = listener.accept().await.expect("accept");

        let mut state = make_state_with_flags(DFlags::default());
        // `make_state_with_flags` winds the write clock back so the tick is
        // immediately overdue; these tests are about the read path, so start
        // from a connection that owes no tick.
        state.last_write_at = Instant::now();
        let conn = crate::tokio::connection::DistConnection {
            socket: Some(receiver_sock),
            state,
        };
        (conn, sender_sock)
    }

    /// A multi-megabyte fragmented message must surface within a handful of
    /// polls, not one 4 KiB read per poll.
    ///
    /// The drive loop here is the one every multi-peer serve loop runs: poll
    /// each peer with a short read window, park when the poll reports nothing.
    /// That park is the multiplier. Before the read loop landed, a read that
    /// completed a fragment produced no decoder events (`FragOutcome::Buffered`
    /// notifies nobody and pushes no event), a read that landed mid-fragment
    /// produced none either, and `poll` reported the same empty vector a
    /// genuinely quiet peer produces. The driver believed it, parked, and the
    /// next 4 KiB went unread for the whole park.
    ///
    /// Fail-when-reverted: restore the single read (drop the loop and return
    /// `Ok(vec![])` when the codec decodes nothing) and this message needs
    /// ~2600 polls and, with the 50 ms park below, over two minutes -- both
    /// assertions fail by more than two orders of magnitude. Measured on this
    /// harness: 135.3 s and 2643 polls before, 14 ms and 1 poll after.
    #[::tokio::test]
    async fn a_bulk_fragmented_message_surfaces_without_a_read_per_park() {
        use ::tokio::io::AsyncWriteExt;

        use crate::{DistEvent, DistMessage};
        use erly_etf::Term;
        use erly_symbols::{Atom, Pid};

        // Comfortably many `FRAGMENT_SIZE` (64 KiB) fragments, so the receiver
        // must survive a long run of reads that decode nothing at all.
        const PAYLOAD: usize = 10 * 1024 * 1024;
        const READ_WINDOW: Duration = Duration::from_millis(50);
        const PARK: Duration = Duration::from_millis(50);

        // Encode the message through a real codec: atom-cache header, real
        // fragmentation, real framing.
        let mut sender_state = make_state_with_flags(DFlags::default());
        sender_state.max_pending_writes_bytes = 64 * 1024 * 1024;
        sender_state
            .enqueue_message(DistMessage::RegSend {
                from: Pid::new(Atom::known("initiator@127.0.0.1"), 1, 0, 1),
                to_name: Atom::known("bulk_sink"),
                message: Term::Binary(vec![0xAB; PAYLOAD]),
                trace_token: None,
            })
            .expect("encode the bulk message");
        let wire: Vec<u8> = sender_state.write_buf.to_vec();
        assert!(
            wire.len() > PAYLOAD,
            "precondition: the encoded frame carries the whole payload"
        );

        let (mut conn, mut sender_sock) = loopback_receiver().await;
        let writer = ::tokio::spawn(async move {
            sender_sock.write_all(&wire).await.expect("write the frame");
            sender_sock.flush().await.expect("flush");
            // Hold the socket open: an EOF would close the connection before
            // the receiver finished draining.
            std::future::pending::<()>().await;
        });

        let start = Instant::now();
        let mut polls = 0_u32;
        let events = loop {
            polls += 1;
            let events = conn.poll_with_timeout(READ_WINDOW).await.expect("poll");
            if !events.is_empty() {
                break events;
            }
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "the bulk message never surfaced ({polls} polls): the read path \
                 is reporting an idle peer while a message is in flight"
            );
            ::tokio::time::sleep(PARK).await;
        };
        let elapsed = start.elapsed();
        writer.abort();

        // One read per poll would need `wire.len() / 4096` polls (~2600 here).
        // The bound is deliberately loose -- a loaded machine may need several
        // windows to receive 10 MiB -- and still fails a revert by more than an
        // order of magnitude: measured on a revert, 586 polls and counting when
        // the guard tripped.
        assert!(
            polls <= 64,
            "a {PAYLOAD}-byte message took {polls} polls ({elapsed:?}); the read \
             path is draining one buffer per poll instead of until the codec \
             decodes something"
        );

        // The payload survived reassembly intact.
        match events.as_slice() {
            [DistEvent::Message(msg)] => match msg.as_ref() {
                DistMessage::RegSend {
                    message: Term::Binary(bytes),
                    ..
                } => assert_eq!(bytes.len(), PAYLOAD, "payload length"),
                other => panic!("expected a RegSend carrying a binary, got {other:?}"),
            },
            other => panic!("expected one message event, got {other:?}"),
        }
    }

    /// A connected peer that sends nothing costs exactly one read window per
    /// poll -- no more wakeups than before the read loop, and no spin.
    ///
    /// This is the constraint the fix is held to as much as the throughput one.
    /// The cheap way to drain a socket faster is to poll it more often, and an
    /// idle clustered node is where that cost lands: the whole reason a driver
    /// parks between polls is to not wake a thousand times a second on a link
    /// with no traffic. The read loop re-enters only after a read that returned
    /// bytes, so with nothing to read the first `timeout` consumes the window
    /// and returns, exactly as one read per poll did.
    ///
    /// Measured under `strace -c` on the same 5 s idle drive loop: 49 polls,
    /// 270 `epoll_wait` and 8 `read` before, 49 polls, 269 `epoll_wait` and 8
    /// `read` after. (tokio caches socket readiness, so an idle connection
    /// issues no read syscall at all once the first one reports `WouldBlock`.)
    #[::tokio::test]
    async fn an_idle_peer_costs_one_read_window_per_poll() {
        const READ_WINDOW: Duration = Duration::from_millis(50);

        let (mut conn, _sender_sock) = loopback_receiver().await;

        for round in 0..3 {
            let start = Instant::now();
            let events = conn.poll_with_timeout(READ_WINDOW).await.expect("poll");
            let elapsed = start.elapsed();
            assert!(events.is_empty(), "an idle peer yields no events");
            assert!(
                elapsed >= READ_WINDOW,
                "round {round}: poll returned after {elapsed:?}, short of its \
                 {READ_WINDOW:?} read window -- a poll that returns early makes \
                 the driver spin"
            );
            assert!(
                elapsed < Duration::from_secs(2),
                "round {round}: poll took {elapsed:?} for a {READ_WINDOW:?} \
                 window -- the read loop must not re-enter without bytes"
            );
        }
    }

    /// A read that decodes a tick returns on that pass; it does not wait out
    /// the rest of the read window.
    ///
    /// The loop's continue condition is "the codec decoded nothing at all," not
    /// "the caller got no events." Ticks are consumed rather than surfaced, so
    /// widening the condition to `out.is_empty()` would keep a tick-only read
    /// looping to the deadline -- and the tick send and dead-peer deadline are
    /// serviced once per call, at the top, so that delays this connection's own
    /// keepalive by most of a window on every tick it receives.
    ///
    /// Fail-when-reverted: change the continue condition to `out.is_empty()`
    /// and the elapsed assertion fails.
    #[::tokio::test]
    async fn a_received_tick_returns_on_the_pass_that_decoded_it() {
        use ::tokio::io::AsyncWriteExt;

        // A tick is a zero-length frame: the 4-byte length prefix and nothing
        // else (`dist_util.erl` sends `<<0:32>>`).
        const TICK: [u8; 4] = [0, 0, 0, 0];
        // Long enough that waiting it out is unmistakable.
        const READ_WINDOW: Duration = Duration::from_secs(5);

        let (mut conn, mut sender_sock) = loopback_receiver().await;
        sender_sock.write_all(&TICK).await.expect("write tick");
        sender_sock.flush().await.expect("flush");

        let start = Instant::now();
        let events = conn.poll_with_timeout(READ_WINDOW).await.expect("poll");
        let elapsed = start.elapsed();

        assert!(events.is_empty(), "ticks are consumed, not surfaced");
        assert_eq!(conn.state.ticks_received, 1, "the tick was decoded");
        assert!(
            elapsed < Duration::from_secs(1),
            "poll took {elapsed:?}: a read that decoded a tick waited out its \
             {READ_WINDOW:?} window instead of returning"
        );
    }

    /// The read scratch keeps its full capacity across a long run of
    /// same-sized frames.
    ///
    /// Fail-when-reverted: replace `feed_read_buf(n)` with the old
    /// `read_buf.split_to(n)` + `feed_bytes(&bytes)` pair and the window
    /// advances 35 bytes per cycle, so capacity walks 4096 -> 1 over ~117
    /// cycles before `BytesMut` reclaims the allocation. The read against
    /// that last byte of spare capacity is the degenerate short read this
    /// guards against: a syscall and a poll round for one byte.
    #[test]
    fn read_buf_capacity_survives_a_long_run_of_frames() {
        let mut state = make_state_with_flags(DFlags::default());
        let initial = state.read_buf.capacity();
        assert!(
            initial >= 4096,
            "precondition: the read scratch starts at its configured capacity, got {initial}"
        );

        // A 35-byte frame is the steady-state small-message size the RTT
        // benchmark measures; the exact bytes do not matter here, only that
        // the same length is consumed on every cycle. Run well past
        // `initial / 35` cycles so a drifting window would have to reclaim.
        const FRAME: usize = 35;
        for cycle in 0..(initial / FRAME * 3) {
            state.read_buf.clear();
            state.read_buf.extend_from_slice(&[0u8; FRAME]);
            let _ = state.feed_read_buf(FRAME);
            assert_eq!(
                state.read_buf.capacity(),
                initial,
                "read scratch lost capacity on cycle {cycle}: the buffer window advanced"
            );
        }
    }

    #[::tokio::test]
    async fn cancelled_flush_write_buf_commits_already_accepted_prefix() {
        struct AcceptThenPending {
            accepted: Vec<u8>,
            first_limit: usize,
            first_done: bool,
        }

        impl AsyncWrite for AcceptThenPending {
            fn poll_write(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<io::Result<usize>> {
                if !self.first_done {
                    self.first_done = true;
                    let n = buf.len().min(self.first_limit);
                    self.accepted.extend_from_slice(&buf[..n]);
                    Poll::Ready(Ok(n))
                } else {
                    Poll::Pending
                }
            }
            fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        let mut state = make_state_with_flags(DFlags::default());
        state.write_buf.extend_from_slice(b"abcdef");
        let mut stream = AcceptThenPending {
            accepted: Vec::new(),
            first_limit: 2,
            first_done: false,
        };

        {
            let fut = flush_write_buf(&mut stream, &mut state);
            tokio::pin!(fut);
            let mut cx = Context::from_waker(std::task::Waker::noop());
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        }

        assert_eq!(stream.accepted, b"ab");
        assert_eq!(&state.write_buf[..], b"cdef");
        assert_eq!(state.bytes_sent, 2);
    }

    #[test]
    fn try_flush_write_buf_commits_accepted_prefix_before_returning_error() {
        struct AcceptThenFail {
            calls: usize,
        }

        impl AsyncWrite for AcceptThenFail {
            fn poll_write(
                mut self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                buf: &[u8],
            ) -> Poll<io::Result<usize>> {
                self.calls += 1;
                if self.calls == 1 {
                    Poll::Ready(Ok(buf.len().min(3)))
                } else {
                    Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "peer gone")))
                }
            }
            fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        let mut state = make_state_with_flags(DFlags::default());
        state.write_buf.extend_from_slice(b"123456");
        let mut stream = AcceptThenFail { calls: 0 };

        let err = try_flush_write_buf(&mut stream, &mut state).unwrap_err();
        assert!(matches!(err, DistTokioError::Write(_)));
        assert_eq!(&state.write_buf[..], b"456");
        assert_eq!(state.bytes_sent, 3);
    }

    #[test]
    fn backpressure_handles_extreme_caps_and_recovers_on_empty_queue() {
        let mut state = make_state_with_flags(DFlags::default());
        state.drain_lifecycle_events();

        // Large cap must not overflow.
        state.max_pending_writes_bytes = usize::MAX;
        state.write_buf.extend_from_slice(b"x");
        state.check_backpressure();
        assert!(!state.backpressure_warned);

        // Small positive cap whose recover threshold truncates to 0 must still
        // recover once the write queue empties.
        state.max_pending_writes_bytes = 2;
        state.backpressure_warn_pct = 50;
        state.backpressure_recover_pct = 25;
        state.write_buf.extend_from_slice(b"yy");
        state.check_backpressure();
        assert!(state.backpressure_warned);

        state.write_buf.clear();
        state.check_backpressure();
        assert!(!state.backpressure_warned);
        let events = state.drain_lifecycle_events();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, DistConnectionEvent::BackpressureRecovered))
        );
    }

    #[test]
    fn next_tick_deadline_returns_none_after_closed_signaled() {
        let mut state = make_state_with_flags(DFlags::default());
        assert!(state.next_tick_deadline().is_some());
        state.signal_closed(crate::NodeDownReason::ConnectionClosed, vec![]);
        assert!(state.next_tick_deadline().is_none());
    }
}
