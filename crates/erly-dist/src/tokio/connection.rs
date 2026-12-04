//! Post-handshake async distribution connection over tokio.
//!
//! Owns a stream of type `S: AsyncRead + AsyncWrite + Unpin + Send` (default
//! `TcpStream`) and drives the sans-io `Connection` state machine from
//! [`crate`] via async reads and writes. Implements the
//! [`AsyncAdapter`] trait.

use std::fmt;
use std::sync::Arc;

use ::tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use ::tokio::net::TcpStream;
use ::tokio::time;

use crate::{
    AsyncAdapter, AtomCacheStats, DFlags, DistEvent, DistMessage, EnqueueError, NodeDownReason,
    PeerInfo, PreparedDistFrame, PreparedDistSend, PreparedDistSendFailure, PreparedDistSpawnReply,
    PreparedDistSpawnReplyFailure, PreparedDistSpawnRequest, PreparedDistSpawnRequestFailure,
    PreparedFrameAdmissionFailure, PreparedFrameCommitFailure, TrafficObserver,
};
use erly_symbols::NodeName;

use crate::tokio::error::DistTokioError;
use crate::tokio::events::{DistConnectionEvent, DistConnectionStats};
use crate::tokio::transport::{AsyncDistState, flush_write_buf, try_flush_write_buf};

// ---------------------------------------------------------------------------
// DistConnection
// ---------------------------------------------------------------------------

/// A fully-established async Erlang distribution connection.
///
/// Generic over the stream type `S: AsyncRead + AsyncWrite + Unpin + Send`.
/// The default instantiation is `DistConnection<TcpStream>`, also exported
/// as [`crate::tokio::TcpDistConnection`] for callers that want an explicit name
/// for the plaintext TCP shape. Any stream implementing the bounds can be
/// driven by the same machinery: an in-memory `tokio::io::DuplexStream`
/// (used by the `in_memory_transport` test), a fault-injecting or recording
/// wrapper, or a future QUIC stream.
///
/// Owns the stream and delegates all post-handshake protocol logic to an
/// internal state wrapper around the sans-io [`Connection`](crate::Connection)
/// state machine.
///
/// `DistConnection<S>` is `Send` whenever `S: Send` (which the bound already
/// requires): all fields are `Send`. It does **not** implement `Sync` because
/// the internal state holds a `VecDeque` and other non-`Sync` fields; wrap
/// with `tokio::sync::Mutex` for multi-task sharing.
///
/// Cancellation safety: `poll().await` is NOT cancellation-safe in the
/// strong sense (partial reads from the OS may be silently discarded if the
/// future is dropped mid-read). Use `select!` with a dedicated task or
/// `tokio::sync::oneshot` to interrupt.
pub struct DistConnection<S = TcpStream>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    // `Option` so we can take ownership on `close()` / drop without unsafe.
    // Invariant: `Some` for the entire live lifetime.
    pub(crate) socket: Option<S>,
    pub(crate) state: AsyncDistState,
}

impl<S> fmt::Debug for DistConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistConnection")
            .field("peer_info", &self.state.peer_info)
            .field("local_node_name", &self.state.local_node_name)
            .field("local_creation", &self.state.local_creation)
            .field("negotiated_flags", &self.state.negotiated_flags)
            .field("write_buf_len", &self.state.pending_write_bytes())
            .field("closed_signaled", &self.state.closed_signaled)
            .field("bytes_sent", &self.state.bytes_sent)
            .field("bytes_received", &self.state.bytes_received)
            .field("messages_sent", &self.state.messages_sent)
            .field("messages_received", &self.state.messages_received)
            .finish_non_exhaustive()
    }
}

impl<S> DistConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.state.peer_info()
    }

    /// The capability flags negotiated during the handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.state.negotiated_flags()
    }

    /// Atom-cache statistics for this connection, or `None` when atom caching
    /// was not negotiated or the connection has been torn down.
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

    /// Whether an admitted segmented frame still owns the adapter FIFO head.
    ///
    /// A caller serializing multiple operation families must keep its outer
    /// cutoff installed until this becomes false. Ordinary encoded output can
    /// then queue behind any bytes already handed to the transport buffer.
    #[doc(hidden)]
    pub fn has_pending_prepared_write(&self) -> bool {
        self.state.prepared_write.is_some()
    }

    /// The net tick time currently in force for this connection.
    ///
    /// Starts at `ConnectOptions::net_ticktime` / `AcceptOptions::net_ticktime`
    /// and tracks every accepted [`Self::set_net_ticktime`] call. This is the
    /// value OTP's `net_kernel:get_net_ticktime/0` reports (in seconds).
    pub fn net_ticktime(&self) -> std::time::Duration {
        self.state.net_ticktime
    }

    /// The interval at which keepalive ticks are sent:
    /// `net_ticktime / tick_intensity`.
    ///
    /// Also the read window [`AsyncAdapter::poll`] uses and the ceiling
    /// [`Self::poll_with_timeout`] clamps its argument to.
    pub fn tick_interval(&self) -> std::time::Duration {
        self.state.tick_interval
    }

    /// The original next periodic tick deadline when current traffic permits it.
    ///
    /// `None` means the connection is closed, its output/read state suppresses
    /// a periodic tick under OTP's visible/hidden traffic rules, or the
    /// configured deadline cannot be represented by the host clock.
    /// This query neither queues a tick nor changes its phase. Drive the next
    /// poll by this deadline while retaining ordinary I/O and shutdown wakes.
    pub fn next_tick_deadline(&self) -> Option<std::time::Instant> {
        self.state.next_tick_deadline()
    }

    /// Change the net tick time on this live connection.
    ///
    /// `tick_intensity` is preserved and the tick interval is re-derived from
    /// it, exactly as OTP's `net_kernel:set_net_ticktime/2` does ("We need to
    /// preserve tick intensity", `net_kernel.erl`
    /// `handle_call({new_ticktime,T,TP}, ...)`). The change takes effect on
    /// the next tick decision: the next [`AsyncAdapter::poll`] /
    /// [`Self::poll_with_timeout`] call sends a tick if the *new* interval has
    /// elapsed since the last write, and sizes its read window from the new
    /// interval. Because the method takes `&mut self` it can only be called
    /// between polls, so there is no window in which a poll already in flight
    /// observes a half-applied change; a poll parked in its read window when
    /// the interval shortens does not return early, so the shortened cadence
    /// begins from the next call.
    ///
    /// The outstanding not-responding deadline is *rescaled*, not recomputed:
    /// the fraction of it already consumed carries across the change, so
    /// shortening the ticktime on a connection that has been quiet for a
    /// while can never declare it dead on the spot. That mirrors OTP, whose
    /// dead-peer detection counts consecutive missed ticks in the connection
    /// process and never resets that count on a ticktime change. See
    /// `AsyncDistState::set_net_ticktime` for the full derivation.
    ///
    /// This is the primitive OTP's `set_net_ticktime/2` transition protocol is
    /// built on, not the protocol itself: rounding the requested ticktime up
    /// to a multiple of the intensity, running an aux ticker at the faster of
    /// the two intervals for the transition period, deferring a *shortening*
    /// to the end of that period, and reporting `{ongoing_change_to, T}`
    /// meanwhile all belong to the caller driving a fleet of connections.
    /// [`Self::health_check`] is the aux-tick primitive for that caller: it
    /// puts a tick on the wire on demand.
    ///
    /// # Errors
    ///
    /// Returns [`DistTokioError::InvalidConfig`] when
    /// `net_ticktime / tick_intensity` would be under 1 ms, which would make
    /// every poll iteration tick; this is the predicate `ConnectOptions`
    /// validation applies at connect time, and mirrors OTP's own floor
    /// (`net_kernel.erl` clamps a requested ticktime below the intensity to
    /// `{I, 1}`: "Max 1 tick per millisecond implies that minimum net tick
    /// time equals intensity"). The connection is left unchanged in that case.
    /// A closed connection is *not* an error: the setter touches no transport,
    /// and the stored value is read only by paths that already return
    /// `Err(Closed)`.
    pub fn set_net_ticktime(
        &mut self,
        net_ticktime: std::time::Duration,
    ) -> Result<(), DistTokioError> {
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
    /// Returns [`DistTokioError::InvalidConfig`] when the divisor is outside
    /// 4..=1000 or the derived interval is below one millisecond. No state is
    /// changed on refusal.
    pub fn set_tick_configuration(
        &mut self,
        net_ticktime: std::time::Duration,
        tick_intensity: u32,
    ) -> Result<(), DistTokioError> {
        self.state
            .set_tick_configuration(net_ticktime, tick_intensity)
    }

    /// Encode and QUEUE a message for transmission WITHOUT flushing to the socket
    /// (the accumulating-producer seam).
    ///
    /// The non-flushing half of [`AsyncAdapter::send`]: where `send` encodes then
    /// awaits a full flush, this only appends the encoded frame to
    /// the write buffer and returns immediately; the bytes are flushed later by
    /// [`Self::try_flush`] (or the next `send` / `poll`). This lets a caller
    /// accumulate multiple frames and drive back-pressure off
    /// [`Self::pending_write_bytes`] (e.g. a `+zdbbl` distribution-buffer busy
    /// watermark) rather than stalling one send at a time on a slow peer.
    ///
    /// Returns `Err(WriteBufferFull)` if the buffer would overflow the configured
    /// `max_pending_writes_bytes`, `Err(Closed)` if the connection is closed, or
    /// `Err(EncodeOnSend)` on a codec error, identical to the encode step of
    /// `send`. Does not touch the socket, so it never blocks and never fails on a
    /// transport error.
    pub fn enqueue(&mut self, msg: DistMessage) -> Result<(), DistTokioError> {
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
    /// when older output has drained and the full frame fits the configured
    /// write bound. [`Self::try_flush`] advances at most one retained chunk or
    /// 64 KiB per call.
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
        self.state.commit_prepared_frame_with(frame, publish)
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
        reply: &PreparedDistSpawnReply,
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
    /// Returns [`DistTokioError::Closed`] after the connection closes.
    pub fn enqueue_aux_tick(&mut self) -> Result<bool, DistTokioError> {
        if self.state.closed_signaled {
            return Err(DistTokioError::Closed);
        }
        self.state.enqueue_aux_tick()
    }

    /// NON-BLOCKING partial flush: push as many queued bytes to the socket as it
    /// accepts right now, returning the number flushed (`0` if not writable).
    ///
    /// The accumulating-producer counterpart of the synchronous flush inside
    /// [`AsyncAdapter::send`]: it never awaits, so a slow peer leaves the residual
    /// bytes queued in the write buffer (observable via
    /// [`Self::pending_write_bytes`]) instead of stalling the caller. Drive this
    /// each serve-loop cycle after [`Self::enqueue`] to move whatever the socket
    /// will take; the buffer accumulates across cycles until the peer drains.
    ///
    /// Returns `Err(Closed)` if the connection is closed. A genuine socket write
    /// error surfaces as `Err(Write(_))`; the caller closes the connection as it
    /// would for a failed [`AsyncAdapter::send`]. A merely-not-writable socket is
    /// `Ok(0)`, not an error.
    pub fn try_flush(&mut self) -> Result<usize, DistTokioError> {
        if self.state.closed_signaled {
            return Err(DistTokioError::Closed);
        }
        let stream = self.socket.as_mut().ok_or(DistTokioError::Closed)?;
        try_flush_write_buf(stream, &mut self.state)
    }

    /// Drain and return all queued lifecycle events.
    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent> {
        self.state.drain_lifecycle_events()
    }

    /// Return a snapshot of cumulative connection statistics.
    pub fn stats(&self) -> DistConnectionStats {
        self.state.stats()
    }

    /// Check that the connection is still alive by sending a tick frame.
    ///
    /// Enqueues a tick and flushes the write buffer to the TCP stream.
    /// Returns `Ok(())` when every queued byte lands. On flush failure,
    /// captures the typed write error into the close reason
    /// (`NodeDownReason::SendNetTickFailed` when the buffer held only the
    /// tick; `NodeDownReason::ConnectionClosed` when user data was also
    /// queued), signals the connection closed, and returns
    /// `Err(DistTokioError::Closed)`. The typed write error is delivered
    /// to the caller via the subsequent `DistEvent::Closed` carrying that
    /// reason on the next `poll` call, which drains queued protocol events
    /// ahead of the terminal closed state; the same record is observable on
    /// the lifecycle channel via [`Self::lifecycle_events`].
    ///
    /// Returns [`DistTokioError::WriteBufferFull`] without sending when the
    /// write buffer has already reached `max_pending_writes_bytes`. Unlike
    /// the periodic tick in [`AsyncAdapter::poll`], a health check has no OTP
    /// analogue and ticks on demand regardless of queued data, so it is the
    /// one path that could otherwise grow the buffer without bound against a
    /// peer that has stopped reading.
    ///
    /// This method does NOT read inbound data and therefore does NOT
    /// consume or discard application messages (monitor DOWN, RPC
    /// replies, gen_server calls, etc.) that the peer may have
    /// pipelined. Those messages remain available from the next
    /// [`AsyncAdapter::poll`] call.
    ///
    /// OTP's `net_tick` mechanism works the same way: ticks are sent on
    /// the write path, and the read path (driven by the `poll` loop) is
    /// where inbound tick replies and the net_ticktime deadline are
    /// checked.
    pub async fn health_check(&mut self) -> Result<(), DistTokioError> {
        if self.state.closed_signaled {
            return Err(DistTokioError::Closed);
        }
        // The same pre-append watermark `enqueue_message` applies: refuse when
        // the ALREADY-queued length has reached the limit, so the buffer
        // overshoots by at most one frame. OTP's `+zdbbl` accounting works the
        // same way (`erts/emulator/beam/dist.c` raises `ERTS_DE_QFLG_BUSY`
        // after the enqueue, on `qsize >= erts_dist_buf_busy_limit`).
        //
        // The check lives HERE and not inside `enqueue_tick`, which the
        // periodic path in `poll_inner` also calls. Two reasons, and they both
        // point the same way:
        //
        // - `health_check` ticks on demand regardless of what is queued, so it
        //   is the only path that can grow the write buffer past the cap
        //   `enqueue_message` enforces -- four bytes per call, without bound,
        //   against a peer that has stopped reading. It has no OTP analogue;
        //   OTP only ticks from `dist_util:need_to_tick/4`.
        // - The periodic path must not refuse. `should_send_tick` clause 3
        //   ticks a HIDDEN peer that has pending writes, which is OTP's rule
        //   verbatim (`dist_util.erl:1235-1236`,
        //   `need_to_tick(hidden, 0, _, _) -> true`, ignoring the pending-write
        //   argument; `send_aux_tick/2` at `dist_util.erl:1240-1244` skips the
        //   tick only for `publish_type = normal`). `poll_inner` propagates the
        //   enqueue error with `?` BEFORE it reads, so a watermark inside
        //   `enqueue_tick` would turn a backpressured hidden peer's `poll` into
        //   `Err(WriteBufferFull)` and discard the inbound events that call was
        //   about to deliver.
        //
        // The TLS sibling keeps its watermark out of `enqueue_tick` for the
        // same reason: its periodic path reaches a non-empty buffer through
        // the hidden-peer clause, so a watermark there would refuse inside
        // `poll` exactly as described above.
        let pending_bytes = self.state.pending_write_bytes();
        if self.state.prepared_write.is_some()
            || pending_bytes >= self.state.max_pending_writes_bytes
        {
            return Err(DistTokioError::WriteBufferFull { pending_bytes });
        }
        // A health check is a dedicated tick send. Capture idleness BEFORE
        // enqueueing so a flush failure on an otherwise-idle connection is
        // attributable to the tick (`SendNetTickFailed`), mirroring the
        // blocking driver and OTP's `{send_net_tick_failed, Error}`. When
        // user data is also queued the cause is unattributable
        // (`ConnectionClosed`).
        let tick_was_idle = !self.state.has_pending_writes();
        self.state.enqueue_tick()?;
        let stream = self.socket.as_mut().ok_or(DistTokioError::Closed)?;
        match flush_write_buf(stream, &mut self.state).await {
            Ok(()) => Ok(()),
            Err(source) => {
                let reason = if tick_was_idle {
                    // Thread the typed transport error into the variant so
                    // callers see the cause at event-emission time. The
                    // connection is now closed; Err(Closed) is the correct
                    // follow-up since subsequent calls also return Err(Closed).
                    NodeDownReason::SendNetTickFailed {
                        source: std::sync::Arc::new(source),
                    }
                } else {
                    drop(source);
                    NodeDownReason::ConnectionClosed
                };
                // Deliver the typed close through the protocol queue: the
                // next poll drains queued events before the closed check, so
                // the caller sees the `Closed` event carrying this reason,
                // exactly as the doc promises, instead of a bare `Err(Closed)`
                // that loses it.
                let events = self.state.signal_closed(reason, vec![]);
                self.state.event_queue.extend(events);
                Err(DistTokioError::Closed)
            }
        }
    }

    /// Poll for events, bounding the inbound read to at most `read_timeout`.
    ///
    /// The short-timeout sibling of [`AsyncAdapter::poll`]: where `poll` blocks
    /// up to one full tick interval (`net_ticktime / tick_intensity`, ~15 s by
    /// default) on a quiet peer, this returns `Ok(vec![])` after at most
    /// `read_timeout` of silence, so a concurrent multi-peer driver can poll
    /// every peer with a short timeout and never let one idle peer stall the
    /// loop. It still services ticks (the overdue-tick send and the dead-peer
    /// deadline run on every call regardless of the read window), so a node
    /// driven exclusively through this method stays net-tick-alive as long as
    /// it is polled at least once per tick interval.
    ///
    /// The read window is clamped to `min(read_timeout, tick_interval)`: a
    /// caller-supplied timeout longer than a tick gains nothing (the tick logic
    /// re-runs each call anyway), and clamping keeps the dead-peer deadline check
    /// timely.
    ///
    /// Cancellation safety matches [`AsyncAdapter::poll`]: dropping the future
    /// mid-read may discard bytes already received from the OS. Because the read
    /// is bounded internally rather than by an outer `timeout`, the common quiet
    /// case (no bytes ready) returns cleanly with nothing lost.
    pub async fn poll_with_timeout(
        &mut self,
        read_timeout: std::time::Duration,
    ) -> Result<Vec<DistEvent>, DistTokioError> {
        let clamped = read_timeout.min(self.state.tick_interval);
        self.poll_inner(clamped).await
    }

    /// Shared poll body: send any overdue tick, then read inbound bytes with the
    /// given `read_timeout` and feed them to the codec.
    ///
    /// `read_timeout` is the inbound-read window for this call only; the tick
    /// schedule and dead-peer deadline are independent of it (a short window
    /// just means the call returns sooner with no events when the peer is
    /// quiet).
    ///
    /// Queued protocol events are delivered before the terminal close check,
    /// so events decoded before a close -- including a close signalled outside
    /// `poll` -- reach the caller ahead of the terminal `Err(Closed)`.
    async fn poll_inner(
        &mut self,
        read_timeout: std::time::Duration,
    ) -> Result<Vec<DistEvent>, DistTokioError> {
        // Return any already-buffered events, ahead of the terminal check:
        // they were decoded before the close and keep their causal order.
        if !self.state.event_queue.is_empty() {
            return Ok(self.state.drain_event_queue_counted());
        }

        if let Some(err) = self.state.pending_bad_frame.take() {
            return Err(err);
        }

        if self.state.closed_signaled {
            return Err(DistTokioError::Closed);
        }

        let stream = self.socket.as_mut().ok_or(DistTokioError::Closed)?;

        // Check dead-peer deadline first.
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

        // Flush any pending writes (user data and/or the tick just enqueued)
        // NON-BLOCKING. A blocking `flush_write_buf` (`write_all`) here would
        // stall the whole poll on a never-reading / stalled peer: a concurrent
        // multi-peer driver (`futures::join_all` over every peer's poll)
        // completes only when EVERY peer's future is ready, so one peer parked in
        // `write_all` on a full socket wedges the shared serve loop and hides
        // traffic on every OTHER peer. `try_flush_write_buf` pushes whatever the
        // socket accepts right now and leaves the residual queued (observable via
        // `pending_write_bytes`); the peer that cannot drain backpressures ONLY
        // itself, and we proceed to the read below so its inbound frames -- and
        // every other peer's -- still flow. A genuinely dead peer is caught by
        // the `is_peer_not_responding` net-tick deadline (checked above on each
        // call from the inbound side), not by blocking on the write side.
        //
        // A merely-not-writable socket returns `Ok(_)` (WouldBlock is not an
        // error); only a REAL transport error surfaces as `Err`, folded to a
        // close exactly as the blocking flush did.
        let flush_result = if self.state.has_pending_writes() {
            Some(try_flush_write_buf(stream, &mut self.state))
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

        // Read until the codec decodes something or `read_timeout` runs out,
        // so ticks are still serviced when the peer is quiet and (with a short
        // timeout) a concurrent driver stays responsive.
        //
        // One read per call is not enough, and the shortfall is not a
        // throughput nicety -- it is a liveness bug. A read that lands in the
        // middle of a frame, or that completes a fragment the `DFLAG_FRAGMENTS`
        // reassembler buffers rather than decodes (`FragOutcome::Buffered`),
        // produces no decoder events at all. Returning `Ok(vec![])` there is
        // indistinguishable from "the peer sent nothing", so a driver that
        // parks between polls -- every multi-peer serve loop does -- sleeps out
        // its whole idle interval with the next chunk already sitting in the
        // socket buffer. Inbound throughput then collapses to one read per
        // park: a 10 MiB message is ~2500 reads at the 4 KiB read scratch and
        // 160 fragments at the 64 KiB `FRAGMENT_SIZE`, none of which decode
        // until the last, so a 50 ms park stretches a two-second transfer past
        // two minutes and the connection dies on the net-tick deadline instead.
        //
        // The blocking sibling has always looped here (`crate::blocking`
        // re-enters its select/read until its event queue is non-empty or the
        // deadline passes); only the tokio adapter read exactly once. This is
        // the sibling equivalence ADR 0016 asks for, not a new policy.
        //
        // What the loop does NOT change:
        //
        // - Idle cost. With nothing to read the first `timeout` consumes the
        //   whole window and returns `Elapsed` -- one wakeup per call, exactly
        //   as before. The loop only re-enters after a read that returned
        //   bytes.
        // - Return cadence for anything that decodes. A tick, a complete frame
        //   or a `Closed` all return on the first pass as they used to, so the
        //   tick send and the dead-peer deadline (both serviced once per call,
        //   above) keep their timing.
        let deadline = time::Instant::now().checked_add(read_timeout);
        // The first pass always attempts a read, even for a zero-length window:
        // callers that pass `Duration::ZERO` want an opportunistic non-blocking
        // drain, and that is what `time::timeout` gives them (it polls the read
        // before the timer). When `Instant::now() + read_timeout` would
        // overflow the platform `Instant` ceiling (e.g. `Duration::MAX`), fall
        // back to an unbounded read rather than panicking.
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
                    // A read error here is terminal, never retryable. Retire
                    // the connection through `signal_closed` before surfacing
                    // the typed source, matching the TLS sibling so later
                    // adapter operations observe `Closed` instead of driving
                    // a dead socket.
                    let _ = self
                        .state
                        .signal_closed(NodeDownReason::ConnectionClosed, vec![]);
                    return Err(DistTokioError::Read(e));
                }
                None => {
                    // Timeout: return empty (no data in this slice).
                    return Ok(vec![]);
                }
            };

            if n == 0 {
                // EOF: peer closed.
                let events = self
                    .state
                    .signal_closed(NodeDownReason::ConnectionClosed, vec![]);
                return Ok(events);
            }

            // Feed bytes into the codec. `feed_read_buf` borrows the prefix
            // instead of splitting it off, so the scratch buffer's window stays
            // put and the next read gets the full capacity back.
            let raw_events = self.state.feed_read_buf(n);

            if raw_events.is_empty() {
                // Bytes consumed, nothing decoded: the read landed mid-frame or
                // the codec buffered a fragment for reassembly. Keep reading
                // within the caller's window instead of reporting a quiet peer.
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
                    DistEvent::BadFrame { source } => {
                        let err = self.state.signal_bad_frame(source);
                        if out.is_empty() {
                            return Err(err);
                        }
                        // Earlier decoded events in this read keep their causal
                        // order and were already counted above: return them now
                        // and surface the terminal decode error on the next
                        // poll without double-counting `messages_received`.
                        self.state.pending_bad_frame = Some(err);
                        return Ok(out);
                    }
                    DistEvent::Tick => {
                        self.state.ticks_received += 1;
                        self.state.push_lifecycle(DistConnectionEvent::TickReceived);
                        // Ticks are not surfaced to the caller.
                    }
                    other => {
                        if matches!(other, DistEvent::Closed { .. }) {
                            // The codec itself emitted Closed (shouldn't happen
                            // post-handshake, but handle defensively).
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

    /// Flush pending writes and close the connection gracefully.
    ///
    /// Close is best-effort and never fails: the return is always
    /// `Ok(())`. A pending write buffer gets one non-blocking flush pass
    /// (residual bytes against a stalled peer are dropped; the socket close
    /// below tears the connection down regardless), and the graceful
    /// half-close is bounded at two seconds -- past that bound the socket
    /// is closed synchronously in [`Drop`] without waiting for the peer's
    /// FIN. A caller that must know whether every byte reached the peer
    /// drives [`Self::try_flush`] to `0` pending bytes before calling this.
    pub async fn close(mut self) -> Result<(), DistTokioError> {
        self.close_in_place().await
    }

    async fn close_in_place(&mut self) -> Result<(), DistTokioError> {
        let stream = match self.socket.as_mut() {
            Some(s) => s,
            None => return Ok(()),
        };

        // Best-effort flush: push whatever the socket accepts right now, but
        // never block. A peer that stopped reading should not be able to hang
        // our shutdown; the residual is dropped on the floor (the socket close
        // below tears down the connection regardless).
        if self.state.has_pending_writes() {
            let _ = try_flush_write_buf(stream, &mut self.state);
        }

        // Bounded graceful shutdown: a half-close writes a TCP FIN and waits
        // for the peer's ACK / FIN. A stalled peer (the exact scenario this
        // connection might be torn down for) would otherwise wedge shutdown.
        // Bound it; if the peer does not cooperate within the bound, fall
        // through to the synchronous socket close in Drop.
        let _ = ::tokio::time::timeout(std::time::Duration::from_secs(2), stream.shutdown()).await;

        // Take the socket so Drop is a no-op.
        self.socket.take();
        Ok(())
    }
}

impl<S> Drop for DistConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    fn drop(&mut self) {
        // Synchronous drop: just take the socket and let the OS close it.
        // We cannot await here, so we skip the graceful shutdown flush.
        // Callers that want a clean close should call `.close().await`.
        self.socket.take();
    }
}

// ---------------------------------------------------------------------------
// AsyncAdapter impl
// ---------------------------------------------------------------------------

impl<S> AsyncAdapter for DistConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    type Error = DistTokioError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), DistTokioError> {
        if self.state.closed_signaled {
            return Err(DistTokioError::Closed);
        }
        // Encode and queue.
        self.state.enqueue_message(msg)?;

        // Flush to the socket. On flush failure, retire the connection through
        // `signal_closed` so lifecycle_events() and subsequent calls observe
        // `Closed`, matching the TLS sibling and OTP's `dist_util.erl`.
        let stream = self.socket.as_mut().ok_or(DistTokioError::Closed)?;
        match flush_write_buf(stream, &mut self.state).await {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = self
                    .state
                    .signal_closed(NodeDownReason::ConnectionClosed, vec![]);
                Err(e)
            }
        }
    }

    fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<DistTokioError>> {
        // Terminal state resolves before any retryable classification: a
        // known-closed connection must answer `Fatal(Closed)`, never
        // backpressure-shaped `BufferFull`.
        if self.state.closed_signaled {
            return Err(EnqueueError::Fatal(DistTokioError::Closed));
        }
        // The watermark is checked here, before the message is handed over,
        // so a refusal can hand it back. `DistConnection::enqueue` applies the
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
        DistConnection::enqueue(self, msg).map_err(EnqueueError::Fatal)
    }

    fn try_flush(&mut self) -> Result<usize, DistTokioError> {
        DistConnection::try_flush(self)
    }

    fn pending_write_bytes(&self) -> usize {
        DistConnection::pending_write_bytes(self)
    }

    /// Drive the connection loop for up to one tick interval and return
    /// whatever events arrived.
    ///
    /// Sends any overdue tick, reads inbound bytes (waiting up to
    /// `tick_interval` for data to arrive), feeds the codec, and returns
    /// decoded events. Returns `Ok(vec![])` when the read deadline elapses
    /// with no data; a quiet peer is not an error. Returns
    /// `DistEvent::Closed` exactly once when the transport closes.
    ///
    /// Cancellation: dropping this future mid-read is safe for the socket but
    /// may lose bytes already received from the OS. Callers should drive
    /// `poll()` from a dedicated task.
    async fn poll(&mut self) -> Result<Vec<DistEvent>, DistTokioError> {
        // The trait poll reads with a timeout of one full tick interval (so a
        // quiet peer still services ticks). `poll_inner` carries the body;
        // `poll_with_timeout` is the short-timeout variant a concurrent
        // multi-peer driver uses so no single quiet peer stalls the loop.
        let read_timeout = self.state.tick_interval;
        self.poll_inner(read_timeout).await
    }

    fn negotiated_flags(&self) -> DFlags {
        self.state.negotiated_flags()
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant};

    use ::tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use erly_symbols::{Atom, NodeName, Pid};

    use super::*;
    use crate::tokio::options::ConnectOptions;
    use crate::{Connection, Framing, Handshake, HandshakeEvent, HandshakeIdentity, HandshakeRole};

    fn make_connection() -> Connection {
        let local_name = NodeName::parse("local@127.0.0.1").unwrap();
        let peer_name = NodeName::parse("peer@127.0.0.1").unwrap();
        let flags = DFlags::default();

        let (initiator_hs, init_out) = Handshake::initiate(
            HandshakeIdentity::new(local_name, 1, HandshakeRole::Initiator, flags),
            peer_name.clone(),
            "secret",
            1,
            Framing::Packet2,
        );
        let acceptor_hs = Handshake::accept(
            HandshakeIdentity::new(peer_name, 2, HandshakeRole::Acceptor, flags),
            "secret",
            Framing::Packet2,
        );

        let mut to_acceptor = init_out;
        let mut to_initiator = Vec::new();
        let mut opt_initiator = Some(initiator_hs);
        let mut opt_acceptor = Some(acceptor_hs);
        let mut init_conn: Option<Connection> = None;

        for _ in 0..32 {
            if let (true, Some(hs)) = (!to_acceptor.is_empty(), opt_acceptor.as_mut()) {
                let mut done = false;
                for ev in hs.feed_bytes(&to_acceptor) {
                    match ev {
                        HandshakeEvent::WriteBytes(b) => to_initiator.extend_from_slice(&b),
                        HandshakeEvent::HandshakeComplete { .. } => done = true,
                        _ => {}
                    }
                }
                to_acceptor.clear();
                if done {
                    opt_acceptor.take();
                }
            }
            if let (true, Some(hs)) = (!to_initiator.is_empty(), opt_initiator.as_mut()) {
                let mut done = false;
                for ev in hs.feed_bytes(&to_initiator) {
                    match ev {
                        HandshakeEvent::WriteBytes(b) => to_acceptor.extend_from_slice(&b),
                        HandshakeEvent::HandshakeComplete { .. } => done = true,
                        _ => {}
                    }
                }
                to_initiator.clear();
                if done {
                    let hs = opt_initiator.take().unwrap();
                    let (conn, _) = hs.into_connection_with_remainder().unwrap();
                    init_conn = Some(conn);
                }
            }
            if init_conn.is_some() {
                break;
            }
        }
        init_conn.expect("initiator handshake must complete")
    }

    fn make_dist_conn<S>(socket: S, tick_interval: Duration) -> DistConnection<S>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let conn = make_connection();
        let local_name = NodeName::parse("local@127.0.0.1").unwrap();
        let peer_info = PeerInfo {
            name: NodeName::parse("peer@127.0.0.1").unwrap(),
            creation: 2,
        };
        let options = ConnectOptions::default();
        let mut state = AsyncDistState::new(
            conn,
            peer_info,
            DFlags::default(),
            &options,
            Instant::now(),
            local_name,
            1,
        );
        state.tick_interval = tick_interval;
        state.drain_lifecycle_events();
        DistConnection {
            socket: Some(socket),
            state,
        }
    }

    fn sample_dist_message() -> DistMessage {
        let local_node = Atom::from_utf8(b"local@127.0.0.1").unwrap();
        let peer_node = Atom::from_utf8(b"peer@127.0.0.1").unwrap();
        DistMessage::Link {
            from: Pid::new(local_node, 1, 0, 1),
            to: Pid::new(peer_node, 2, 0, 2),
        }
    }

    struct FailingStream {
        read_err: Option<io::ErrorKind>,
        write_err: Option<io::ErrorKind>,
        read_calls: usize,
    }

    impl AsyncRead for FailingStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            self.read_calls += 1;
            if let Some(kind) = self.read_err {
                Poll::Ready(Err(io::Error::new(kind, "injected read error")))
            } else {
                Poll::Ready(Ok(()))
            }
        }
    }

    impl AsyncWrite for FailingStream {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if let Some(kind) = self.write_err {
                Poll::Ready(Err(io::Error::new(kind, "injected write error")))
            } else {
                Poll::Ready(Ok(buf.len()))
            }
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[::tokio::test]
    async fn poll_with_duration_max_read_timeout_does_not_panic() {
        let (client_io, server_io) = ::tokio::io::duplex(4096);
        let mut conn = make_dist_conn(client_io, Duration::MAX);
        // Closing the peer immediately yields EOF so the unbounded read returns
        // without blocking while exercising the `Duration::MAX` deadline path.
        drop(server_io);

        let events = conn
            .poll_with_timeout(Duration::MAX)
            .await
            .expect("EOF closes cleanly without panicking on Duration::MAX");
        assert!(
            matches!(
                events.as_slice(),
                [DistEvent::Closed {
                    reason: NodeDownReason::ConnectionClosed
                }]
            ),
            "unexpected events: {events:?}"
        );
    }

    #[::tokio::test]
    async fn poll_read_error_retires_connection_and_subsequent_ops_report_closed() {
        let stream = FailingStream {
            read_err: Some(io::ErrorKind::ConnectionReset),
            write_err: None,
            read_calls: 0,
        };
        let mut conn = make_dist_conn(stream, Duration::from_secs(15));
        // Pre-fill write buffer above watermark so we also verify `AsyncAdapter::enqueue`
        // reports `Fatal(Closed)` rather than retryable `BufferFull` after retirement.
        conn.state.max_pending_writes_bytes = 4;

        let err = conn
            .poll()
            .await
            .expect_err("injected read error must fail");
        assert!(
            matches!(err, DistTokioError::Read(ref io_err) if io_err.kind() == io::ErrorKind::ConnectionReset),
            "unexpected error: {err:?}"
        );
        assert!(
            conn.state.closed_signaled,
            "read error must retire connection"
        );
        let lifecycle = conn.lifecycle_events();
        assert!(
            lifecycle
                .iter()
                .any(|ev| matches!(ev, DistConnectionEvent::Closed)),
            "expected Closed lifecycle event, got {lifecycle:?}"
        );

        // Subsequent poll must short-circuit to Closed without touching the dead socket again.
        assert!(matches!(conn.poll().await, Err(DistTokioError::Closed)));
        assert_eq!(conn.socket.as_ref().unwrap().read_calls, 1);

        // Fill write_buf past watermark after retirement; enqueue must still return Fatal(Closed).
        conn.state.write_buf.extend_from_slice(b"12345678");
        assert!(matches!(
            AsyncAdapter::enqueue(&mut conn, sample_dist_message()),
            Err(EnqueueError::Fatal(DistTokioError::Closed))
        ));
        assert!(matches!(
            AsyncAdapter::send(&mut conn, sample_dist_message()).await,
            Err(DistTokioError::Closed)
        ));
    }

    #[::tokio::test]
    async fn send_write_error_retires_connection() {
        let stream = FailingStream {
            read_err: None,
            write_err: Some(io::ErrorKind::BrokenPipe),
            read_calls: 0,
        };
        let mut conn = make_dist_conn(stream, Duration::from_secs(15));

        let err = AsyncAdapter::send(&mut conn, sample_dist_message())
            .await
            .expect_err("injected write error must fail");
        assert!(
            matches!(err, DistTokioError::Write(ref io_err) if io_err.kind() == io::ErrorKind::BrokenPipe),
            "unexpected error: {err:?}"
        );
        assert!(
            conn.state.closed_signaled,
            "send write error must retire connection"
        );
        assert!(matches!(conn.poll().await, Err(DistTokioError::Closed)));
        assert!(matches!(
            AsyncAdapter::enqueue(&mut conn, sample_dist_message()),
            Err(EnqueueError::Fatal(DistTokioError::Closed))
        ));
    }
}
