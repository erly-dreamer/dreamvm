//! Shared post-handshake driver for blocking distribution adapters.
//!
//! Exposes [`BlockingDistState`], [`DriverError`], and the driver functions
//! (`poll`, `send`, `send_blocking`, `health_check`, `close`).
//!
//! `pub` so the TLS adapter (`crate::blocking::tls`) can wire a
//! `BlockingTransport for TlsStream` impl and delegate to the same loop.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::{
    AtomCacheStats, Connection, DFlags, DistEvent, DistMessage, NodeDownReason, PeerInfo,
    TrafficObserver,
};
use bytes::{Buf, BytesMut};
use erly_symbols::NodeName;

use crate::blocking::error::DistBlockingError;
use crate::blocking::events::{DistConnectionEvent, DistConnectionStats, TimeoutStage};
use crate::blocking::internal::{deadline_after, wait_writable_until};
use crate::blocking::tick::TickConfig;
use crate::blocking::transport::BlockingTransport;

fn scale_backpressure_pct(cap: usize, pct: u8) -> usize {
    let pct = usize::from(pct);
    (cap / 100) * pct + ((cap % 100) * pct) / 100
}

pub(crate) const LIFECYCLE_QUEUE_CAPACITY: usize = 4096;

/// How long [`close`] will keep trying to push queued bytes to the peer before
/// abandoning them. Close is best-effort and must not park a caller's thread
/// indefinitely behind a peer that has stopped reading.
const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Process-unique incarnation counter for blocking dist connections.
///
/// Each [`BlockingDistState`] claims one value at construction. The
/// `health_check` probe uses it to synthesise a `from_pid` and reference that
/// are unique across connections, the way a real Erlang node never reuses a
/// pid or reference across process incarnations. The probe is synchronous
/// (one in-flight per connection, and the receive loop accepts the sole
/// inbound reply), so distinct identities are not required for correctness;
/// this keeps the wire identity distinct per connection rather than reusing a
/// fixed `<node.0.0>` across every probe. Mirrors `crate::rpc`'s
/// `NEXT_RPC_INSTANCE`.
static NEXT_DIST_INSTANCE: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// DriverError
// ---------------------------------------------------------------------------

/// Internal error type for the shared driver functions.
///
/// `pub` so the TLS adapter (`crate::blocking::tls`) can write
/// `impl From<DriverError> for TlsDistBlockingError` without redefining the
/// shape. Callers see the per-adapter error type (`DistBlockingError` or
/// `TlsDistBlockingError`), not this type directly.
#[derive(Debug)]
pub enum DriverError {
    /// A socket read failed.
    Read {
        /// The underlying I/O error.
        source: io::Error,
    },
    /// A socket write failed.
    Write {
        /// The underlying I/O error.
        source: io::Error,
    },
    /// A timeout occurred at the given stage.
    Timeout {
        /// Which stage timed out.
        stage: TimeoutStage,
    },
    /// `Connection::send` failed to encode the outbound message.
    EncodeOnSend {
        /// The underlying state-machine error.
        source: crate::DistError,
    },
    /// `Connection::feed_bytes` returned a `BadFrame` event.
    DecodeAfterHandshake {
        /// The underlying state-machine error.
        source: crate::DistError,
    },
    /// Bytes were already queued up to `TickConfig::max_pending_writes_bytes`
    /// when another message was offered.
    WriteBufferFull {
        /// Bytes queued in the write buffer when the message was refused.
        pending_bytes: usize,
    },
    /// No inbound data within `net_ticktime`; peer is declared dead.
    PeerNotResponding,
    /// A health-check reply did not match the expected shape.
    HealthCheckMismatch,
    /// The connection has already been closed.
    Closed,
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { source } => write!(f, "driver socket read failed: {source}"),
            Self::Write { source } => write!(f, "driver socket write failed: {source}"),
            Self::Timeout { stage } => write!(f, "driver {stage} timed out"),
            Self::EncodeOnSend { source } => {
                write!(f, "driver encode-on-send failed: {source}")
            }
            Self::DecodeAfterHandshake { source } => {
                write!(f, "driver post-handshake decode failed: {source}")
            }
            Self::WriteBufferFull { pending_bytes } => {
                write!(f, "driver write buffer full: {pending_bytes} bytes pending")
            }
            Self::PeerNotResponding => {
                write!(f, "driver peer not responding within net_ticktime")
            }
            Self::HealthCheckMismatch => {
                write!(f, "driver health-check reply did not match expected shape")
            }
            Self::Closed => write!(f, "driver connection is already closed"),
        }
    }
}

impl std::error::Error for DriverError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source } | Self::Write { source } => Some(source),
            Self::EncodeOnSend { source } | Self::DecodeAfterHandshake { source } => Some(source),
            _ => None,
        }
    }
}

impl From<DriverError> for DistBlockingError {
    fn from(e: DriverError) -> Self {
        match e {
            DriverError::Read { source } => DistBlockingError::Read { source },
            DriverError::Write { source } => DistBlockingError::Write { source },
            DriverError::Timeout { stage } => DistBlockingError::Timeout { stage },
            DriverError::EncodeOnSend { source } => DistBlockingError::EncodeOnSend { source },
            DriverError::DecodeAfterHandshake { source } => {
                DistBlockingError::DecodeAfterHandshake { source }
            }
            DriverError::WriteBufferFull { pending_bytes } => {
                DistBlockingError::WriteBufferFull { pending_bytes }
            }
            DriverError::PeerNotResponding => DistBlockingError::PeerNotResponding,
            DriverError::HealthCheckMismatch => DistBlockingError::HealthCheckMismatch,
            DriverError::Closed => DistBlockingError::Closed,
        }
    }
}

/// Scale `remaining` from an `old` net tick time onto a `new` one, preserving
/// the fraction of the deadline already consumed.
///
/// The continuous analogue of OTP carrying its `#tick{}` missed-tick count
/// across a ticktime change; see [`BlockingDistState::set_net_ticktime`] for
/// the derivation. The tokio sibling carries the same six lines in
/// `crate::tokio::transport`; they are peers, neither depends on the
/// other, and neither crate's public surface is the right home for tick
/// arithmetic the TLS adapters will eventually want too.
///
/// `old` is never zero: `TickConfig::default` is 60 s and every accepted
/// change keeps `net_ticktime / tick_intensity >= 1ms` with
/// `tick_intensity >= 4`. `remaining <= old` by construction (the deadline is
/// only ever set to `now + net_ticktime` and then counts down), so the result
/// never exceeds `new` -- which the `min` both enforces and, on the u128
/// overflow arm, saturates to.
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
// BlockingDistState
// ---------------------------------------------------------------------------

/// Shared post-handshake state for blocking distribution adapters.
///
/// Holds every field that the driver loop needs except the transport itself.
/// The transport is kept outside so `DistConnection` (plaintext) and
/// `TlsDistConnection` (TLS, in the `crate::blocking::tls` sibling) can
/// own their transport-specific type while delegating all I/O-loop logic here.
///
/// `pub` so the TLS adapter can hold a `BlockingDistState` field directly
/// and call the driver functions.
pub struct BlockingDistState {
    pub(crate) connection: Option<Connection>,
    /// The validated identity of the remote peer.
    pub(crate) peer_info: PeerInfo,
    /// The capability flags negotiated during the dist handshake.
    pub(crate) negotiated_flags: DFlags,
    /// Pre-allocated read buffer; reused across `poll` calls.
    pub(crate) read_buf: Vec<u8>,
    /// Write coalescing buffer; bytes queued for transmission.
    ///
    /// Successfully written prefixes advance without shifting the queued
    /// suffix after each partial transport write.
    pub(crate) write_buf: BytesMut,
    pub(crate) tick: TickConfig,
    /// Bumped after any successful flush of non-tick bytes (or after a tick).
    pub(crate) last_write_at: Instant,
    /// Bumped after any successful inbound read (any non-zero bytes received).
    pub(crate) last_read_at: Instant,
    /// Instant at which a silent peer is declared not responding.
    ///
    /// Distinct from [`Self::last_read_at`], which is an *observation* (when
    /// bytes last arrived). This is the *decision deadline*, a function of
    /// both that observation and the ticktime history: an inbound read re-arms
    /// it to `now + net_ticktime`, and [`Self::set_net_ticktime`] rescales
    /// whatever is left of it rather than recomputing it from `last_read_at`.
    /// The two coincide except after a live ticktime change; see
    /// `set_net_ticktime` for why they must.
    pub(crate) not_responding_at: Instant,
    /// `bytes_received` snapshot taken when the most recent tick was sent.
    ///
    /// Used to detect "nothing read since last tick" for hidden-peer tick
    /// logic (OTP's `need_to_tick(hidden, RDiff=0, _, _) -> true`): when
    /// this equals `bytes_received`, no OS-level bytes have arrived since
    /// the last tick firing.
    pub(crate) bytes_received_at_last_tick: u64,
    /// Events buffered between `poll` calls.
    pub(crate) event_queue: VecDeque<DistEvent>,
    /// Bounded lifecycle event queue (max 4096 entries).
    pub(crate) lifecycle_queue: VecDeque<DistConnectionEvent>,
    /// True after `DistEvent::Closed` has been emitted to a caller.
    pub(crate) closed_signaled: bool,
    /// Cumulative statistics.
    pub(crate) bytes_sent: u64,
    pub(crate) bytes_received: u64,
    pub(crate) messages_sent: u64,
    pub(crate) messages_received: u64,
    pub(crate) ticks_sent: u64,
    pub(crate) ticks_received: u64,
    pub(crate) last_event_at: Option<Instant>,
    pub(crate) connected_at: Instant,
    /// Backpressure hysteresis state.
    pub(crate) backpressure_warned: bool,
    /// Count of keepalive ticks queued in `write_buf` that have not yet fully
    /// left the queue. `ticks_sent` / [`DistConnectionEvent::TickSent`] fire
    /// once per queued tick when the queue drains (possibly across several
    /// partial flushes), not when a tick is enqueued, so the counters mean
    /// "tick on the wire" even if multiple ticks queue behind a stalled write.
    pub(crate) pending_ticks: u32,
    /// Local node identity; used by `health_check` to build a `from_pid` so
    /// the reply is addressed back to us, not to the peer's own node.
    pub(crate) local_node_name: NodeName,
    pub(crate) local_creation: u32,
    /// Process-unique incarnation slice, claimed from [`NEXT_DIST_INSTANCE`]
    /// at construction. Gives the `health_check` probe a `from_pid` /
    /// reference identity that is unique across connections.
    pub(crate) instance: u64,
}

/// `now + window` for the dead-peer deadline.
///
/// `Instant` addition panics when the sum is not representable, and
/// `net_ticktime` is caller configuration. An unrepresentable window
/// saturates to a ten-year horizon (the same cap `deadline_after` uses), then
/// to `now`, so the constructor and `poll` stay infallible.
fn dead_peer_deadline(now: Instant, window: Duration) -> Instant {
    now.checked_add(window)
        .or_else(|| now.checked_add(Duration::from_secs(60 * 60 * 24 * 365 * 10)))
        .unwrap_or(now)
}

impl BlockingDistState {
    /// Construct a fresh `BlockingDistState` from handshake outputs.
    ///
    /// The dead-peer deadline is `now + tick.net_ticktime`. If that sum is not
    /// representable as an `Instant` it saturates to ten years after `now`,
    /// and to `now` itself when even that overflows, so construction and
    /// `poll` never panic on extreme caller clocks or tick settings.
    ///
    /// The lifecycle queue is pre-seeded with `HandshakeBegin` +
    /// `HandshakeComplete` so callers see both events regardless of whether
    /// the connection came from `connect` or `accept`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        connection: Connection,
        peer_info: PeerInfo,
        negotiated_flags: DFlags,
        tick: TickConfig,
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
            read_buf: vec![0u8; 4096],
            write_buf: BytesMut::new(),
            not_responding_at: dead_peer_deadline(now, tick.net_ticktime),
            tick,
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
            pending_ticks: 0,
            local_node_name,
            local_creation,
            instance: NEXT_DIST_INSTANCE.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Compute the readiness-wait slice duration for the waker-based poll loop.
    ///
    /// Returns `min(remaining, tick_interval, until_next_tick)` clamped to a
    /// 1 ms lower bound. Used by adapter crates to compute their readiness-wait
    /// timeout so the poll loop wakes for tick management on schedule. Public
    /// so the TLS sibling module (`crate::blocking::tls`) can use the same
    /// logic without duplicating field access.
    pub fn poll_select_slice(
        &self,
        now: std::time::Instant,
        remaining: std::time::Duration,
    ) -> std::time::Duration {
        let tick_interval = self.tick.tick_interval();
        let until_tick =
            tick_interval.saturating_sub(now.saturating_duration_since(self.last_write_at));
        remaining
            .min(tick_interval)
            .min(until_tick)
            .max(std::time::Duration::from_millis(1))
    }

    /// The net tick time currently in force for this connection.
    ///
    /// Starts at the `TickConfig::net_ticktime` the connection was built with
    /// and tracks every accepted [`Self::set_net_ticktime`] call. This is the
    /// value OTP's `net_kernel:get_net_ticktime/0` reports (in seconds).
    pub fn net_ticktime(&self) -> Duration {
        self.tick.net_ticktime
    }

    /// The interval at which keepalive ticks are sent:
    /// `net_ticktime / tick_intensity`.
    pub fn tick_interval(&self) -> Duration {
        self.tick.tick_interval()
    }

    /// Change the net tick time on a live connection.
    ///
    /// Sets `net_ticktime`, re-derives the tick interval from the unchanged
    /// `tick_intensity`, and rescales the outstanding not-responding deadline.
    /// The next [`poll`] iteration reads the new interval for its tick
    /// decision, its readiness-wait slice, and its dead-peer deadline.
    ///
    /// `tick_intensity` is preserved, exactly as OTP's
    /// `net_kernel:set_net_ticktime/2` does ("We need to preserve tick
    /// intensity and net tick time needs to be a multiple of tick
    /// intensity...", `net_kernel.erl` `handle_call({new_ticktime,T,TP},
    /// ...)`).
    ///
    /// ## Why the deadline is rescaled rather than recomputed
    ///
    /// OTP's dead-peer detection is *count*-based, not wall-clock based.
    /// `dist_util:send_tick/2` keeps a `#tick{tick, ticked}` pair and returns
    /// `{error, not_responding}` only when `tick_intensity` consecutive tick
    /// events have fired with no advance in the OS-level read counter. A
    /// ticktime change never touches that count: `net_kernel` messages the
    /// *ticker* process with a new interval and never notifies the connection
    /// owner at all. A peer that has missed `k` of `intensity` ticks therefore
    /// still gets `intensity - k` more tick periods -- at the new, possibly
    /// much shorter, period -- before it dies.
    ///
    /// This deadline is the continuous analogue of that count, so the faithful
    /// translation of "the count survives the change" is "the *fraction* of
    /// the deadline already consumed survives the change": the remaining time
    /// scales by `new / old`. Recomputing it as `last_read_at + net_ticktime`
    /// would declare a healthy connection dead the instant a caller shortened
    /// the ticktime past its current silence, which OTP cannot do.
    ///
    /// OTP's round-up of the requested ticktime to a multiple of the intensity
    /// is deliberately not applied here: OTP needs it because `NT div I` must
    /// be exact in integer milliseconds and its deadline is `I` ticks of `NT
    /// div I`, whereas this driver stores the requested `net_ticktime` and
    /// compares against it directly. A caller implementing OTP's
    /// `set_net_ticktime/2` transition protocol (the `#tick_change{}` state
    /// machine, the aux ticker, `{ongoing_change_to, T}`) rounds before
    /// calling here, and drives aux ticks with [`health_check`].
    ///
    /// # Errors
    ///
    /// Returns [`DistBlockingError::InvalidTickConfig`] when
    /// `net_ticktime / tick_intensity` would be under 1 ms, which would make
    /// every poll iteration tick. It mirrors OTP's own floor (`net_kernel.erl`
    /// clamps a requested ticktime below the intensity to `{I, 1}`: "Max 1
    /// tick per millisecond implies that minimum net tick time equals
    /// intensity"). Erly refuses rather than clamps so the caller learns its
    /// request was not honoured. State is left completely unchanged when this
    /// fires.
    pub fn set_net_ticktime(&mut self, net_ticktime: Duration) -> Result<(), DistBlockingError> {
        if net_ticktime / self.tick.tick_intensity < Duration::from_millis(1) {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "net_ticktime / tick_intensity must be at least 1ms; \
                         increase net_ticktime or decrease tick_intensity",
            });
        }

        let now = self.tick.clock_now();
        let remaining = self.not_responding_at.saturating_duration_since(now);
        self.not_responding_at = dead_peer_deadline(
            now,
            rescale(remaining, self.tick.net_ticktime, net_ticktime),
        );
        self.tick.net_ticktime = net_ticktime;
        Ok(())
    }

    /// The validated identity of the remote peer.
    pub fn peer_info(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// The capability flags negotiated during the dist handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }

    /// Atom-cache statistics for the live connection, or `None` when
    /// `DFLAG_DIST_HDR_ATOM_CACHE` was not negotiated or the connection has
    /// already been torn down.
    pub fn atom_cache_stats(&self) -> Option<AtomCacheStats> {
        self.connection.as_ref().and_then(|c| c.atom_cache_stats())
    }

    /// This node's name as established by the handshake. For a dynamic-name
    /// (`DFLAG_NAME_ME`) connection this is the name the acceptor assigned,
    /// not the placeholder host the initiator started with.
    pub fn local_node_name(&self) -> &NodeName {
        &self.local_node_name
    }

    /// This node's creation as established by the handshake (the
    /// acceptor-assigned value on a dynamic-name connection).
    pub fn local_creation(&self) -> u32 {
        self.local_creation
    }

    /// Register a [`TrafficObserver`] on the underlying sans-io connection.
    pub fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>) {
        if let Some(c) = self.connection.as_mut() {
            c.set_traffic_observer(observer);
        }
    }

    /// Remove any registered [`TrafficObserver`].
    pub fn clear_traffic_observer(&mut self) {
        if let Some(c) = self.connection.as_mut() {
            c.clear_traffic_observer();
        }
    }

    /// Number of bytes currently queued in the write buffer.
    pub fn write_buf_len(&self) -> usize {
        self.write_buf.len()
    }

    /// Drain and return all queued lifecycle events. The internal queue is
    /// bounded at 4096 entries; the oldest entry is dropped when the queue
    /// is full. Call this periodically to avoid missing events under
    /// sustained load.
    pub fn drain_lifecycle_events(&mut self) -> Vec<DistConnectionEvent> {
        self.lifecycle_queue.drain(..).collect()
    }

    /// Return a snapshot of cumulative connection statistics.
    pub fn stats(&self) -> DistConnectionStats {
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

    /// Push a lifecycle event, dropping the oldest entry if the queue is full.
    pub(crate) fn push_lifecycle(&mut self, event: DistConnectionEvent) {
        if self.lifecycle_queue.len() >= LIFECYCLE_QUEUE_CAPACITY {
            self.lifecycle_queue.pop_front();
        }
        self.lifecycle_queue.push_back(event);
    }

    /// Check and emit backpressure events after a write-buffer change.
    pub(crate) fn check_backpressure(&mut self) {
        let cap = self.tick.max_pending_writes_bytes;
        let len = self.write_buf.len();
        let warn_threshold = scale_backpressure_pct(cap, self.tick.backpressure_warn_pct);
        let recover_threshold = scale_backpressure_pct(cap, self.tick.backpressure_recover_pct);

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

    /// Record the connection-closed transition once, without returning it.
    ///
    /// Used at closure sites whose outcome is a typed error rather than a
    /// `poll` batch (`send`'s terminal write failure, the local graceful
    /// `close`): the follow-up `DistEvent::Closed` stays in `event_queue` for
    /// the caller's next poll. Idempotent on `closed_signaled`.
    fn mark_closed(&mut self, reason: NodeDownReason) {
        if !self.closed_signaled {
            self.closed_signaled = true;
            self.push_lifecycle(DistConnectionEvent::Closed);
            self.event_queue.push_back(DistEvent::Closed { reason });
        }
    }

    /// First-time-closure helper used at every peer-drop detection site in
    /// `poll`.
    ///
    /// On the first call, sets `closed_signaled`, appends
    /// `DistEvent::Closed { reason }`, and returns `Ok` with all buffered
    /// events plus the close signal. On subsequent calls returns `Err(err)`.
    ///
    /// `reason` is the OTP `nodedown_reason` value; the caller passes
    /// it explicitly because it cannot be derived from `err` alone: a
    /// `DriverError::Write` arises both from a failed *tick* send
    /// (`send_net_tick_failed`) and from a failed flush of queued *user* data
    /// (a dying connection, `connection_closed`), and the two are
    /// indistinguishable by error shape. The detecting call discards `err`:
    /// the coarse `reason` in the `Closed` event carries the cause, and
    /// later `poll` calls report the generic `DriverError::Closed` (or
    /// `PeerNotResponding` once the dead-peer deadline has expired).
    pub(crate) fn signal_closed_or_err(
        &mut self,
        reason: NodeDownReason,
        err: DriverError,
    ) -> Result<Vec<DistEvent>, DriverError> {
        if self.closed_signaled {
            return Err(err);
        }
        self.mark_closed(reason);
        Ok(self.event_queue.drain(..).collect())
    }

    /// Complete deferred tick sends when `write_buf` has fully drained.
    ///
    /// A no-op while the queue still holds bytes: the write clock advances
    /// and each in-flight tick counts as sent exactly once when its bytes
    /// leave the queue -- whether that happened in the tick step's own flush,
    /// in a later partial flush's completion, or in `close`'s final flush.
    fn note_write_drained(&mut self) {
        if !self.write_buf.is_empty() {
            return;
        }
        self.last_write_at = self.tick.clock_now();
        let drained = std::mem::take(&mut self.pending_ticks);
        for _ in 0..drained {
            self.ticks_sent += 1;
            self.push_lifecycle(DistConnectionEvent::TickSent);
        }
    }

    /// Feed bytes that the peer pipelined immediately after the final
    /// handshake frame into the freshly-built connection state.
    ///
    /// Single remainder owner for every handshake-completion site: adapters
    /// that complete the handshake externally (e.g. `crate::blocking::tls`)
    /// call this instead of driving `Connection::feed_bytes` directly, so the
    /// tick accounting and the BadFrame close path cannot drift between
    /// adapters. On a `BadFrame` event the method sets `closed_signaled` (the
    /// connection is brand-new at this point; the flag cannot already be set),
    /// enqueues `DistEvent::Closed { ConnectionClosed }` plus a lifecycle
    /// `Closed`, and returns `Err(source)` carrying the decode error; the
    /// caller maps it to the adapter-specific error type (e.g.
    /// `TlsDistBlockingError::DecodeAfterHandshake`). All non-error events are
    /// queued internally with the same byte, message, and tick accounting the
    /// steady-state read loop applies (bytes into `bytes_received`, ticks into
    /// `ticks_received` / `TickReceived`, messages into `messages_received`,
    /// and the read / dead-peer / event clocks advanced once). Returns
    /// `Ok(())` when all events are accepted cleanly or `remainder` is empty.
    pub fn feed_remainder(&mut self, remainder: Vec<u8>) -> Result<(), crate::DistError> {
        if remainder.is_empty() {
            return Ok(());
        }
        let conn = match self.connection.as_mut() {
            Some(c) => c,
            None => return Ok(()),
        };
        // The remainder arrived on the wire, so the byte and keepalive
        // accounting matches what the read loop would have applied to these
        // bytes: they advance `bytes_received`, the read clock, and the
        // dead-peer deadline.
        let now = self.tick.clock_now();
        self.bytes_received += remainder.len() as u64;
        self.last_read_at = now;
        self.not_responding_at = dead_peer_deadline(now, self.tick.net_ticktime);
        let mut any_event = false;
        for event in conn.feed_bytes(&remainder) {
            any_event = true;
            match event {
                DistEvent::BadFrame { source } => {
                    self.closed_signaled = true;
                    self.push_lifecycle(DistConnectionEvent::Closed);
                    self.event_queue.push_back(DistEvent::Closed {
                        reason: NodeDownReason::ConnectionClosed,
                    });
                    return Err(source);
                }
                DistEvent::Tick => {
                    // Count ticks from the remainder path the same way the
                    // main read loop does so that any Tick in event_queue is
                    // pre-counted regardless of path.
                    self.ticks_received += 1;
                    self.push_lifecycle(DistConnectionEvent::TickReceived);
                    self.event_queue.push_back(DistEvent::Tick);
                }
                DistEvent::Message(msg) => {
                    self.messages_received += 1;
                    self.event_queue.push_back(DistEvent::Message(msg));
                }
                other => {
                    self.event_queue.push_back(other);
                }
            }
        }
        if any_event {
            self.last_event_at = Some(now);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Private helpers
// ---------------------------------------------------------------------------

/// Hex-dump an outbound encoded dist message to stderr when
/// `ERLY_DIST_HEXDUMP` is set.
///
/// The gate keeps the disabled path down to a single `std::env::var` lookup
/// per encoded message, cheap but not free. When the var IS set, every
/// outbound `DistMessage`'s encoded bytes are printed as a single hex line
/// tagged `[dist_send]`. Reach for this when investigating
/// wire-level protocol bugs against real OTP peers; the bytes can be diffed
/// against what OTP itself would emit for the equivalent logical send.
///
/// Limitation: tick frames are not captured (they go through the dedicated
/// `send_tick` path); only `DistMessage`-bearing frames appear. A fragmented
/// outbound message appears as its concatenated fragment frames, one dump
/// per message.
fn maybe_hexdump_send(bytes: &[u8]) {
    if std::env::var("ERLY_DIST_HEXDUMP").is_ok() {
        let hex: String = bytes.iter().map(|b| format!("{:02x}", b)).collect();
        eprintln!("[dist_send] {} bytes: {}", bytes.len(), hex);
    }
}

/// Write as much of `buf` as the transport accepts without blocking.
///
/// Successfully written bytes are consumed from `buf`.
///
/// `Ok(())` means "made all the progress the socket allowed", **not** "the
/// buffer is empty": on a non-blocking socket a short write followed by
/// `WouldBlock` is the normal outcome under backpressure. Callers test
/// `buf.is_empty()` to learn whether the queue drained. `Err` is reserved for
/// errors that are the socket's own (a peer reset, a broken pipe, an
/// `ETIMEDOUT` the kernel raised after exhausting retransmits) plus the
/// terminal non-progress case: a transport that returns `Ok(0)` for a
/// non-empty buffer has, per the [`io::Write`] contract, given no indication
/// that retrying would ever make progress, so it is surfaced as `WriteZero`
/// instead of being folded with the `WouldBlock` backpressure that leaves the
/// residual queued.
fn try_flush_write_buf<T: BlockingTransport>(
    buf: &mut BytesMut,
    transport: &mut T,
) -> io::Result<()> {
    while !buf.is_empty() {
        match transport.write(buf) {
            // Terminal non-progress: unlike `WouldBlock`, nothing here says a
            // retry would succeed. Surface it rather than silently treating a
            // wedged writer as temporary pressure.
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "transport accepted no bytes from a non-empty write buffer",
                ));
            }
            Ok(n) => {
                buf.advance(n);
            }
            // The socket is non-blocking for the connection's whole life, so a
            // short write is the ordinary steady-state outcome, not a failure:
            // stop, and leave the residual queued for the next attempt.
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Driver functions
// ---------------------------------------------------------------------------

/// Drive the connection for up to `timeout`.
///
/// In one call:
/// 1. Returns any buffered events immediately.
/// 2. Checks the dead-peer deadline (`net_ticktime` after the last inbound
///    read, rescaled by any live `set_net_ticktime` change).
/// 3. Flushes the write buffer opportunistically.
/// 4. Sends a tick frame if the tick interval has elapsed.
/// 5. Waits for the socket or the wakeup pipe via `poll(2)`.
/// 6. If the wakeup pipe fired, drains it and returns empty (caller
///    re-loops to drain commands).
/// 7. If the socket fired, reads available bytes from the transport.
/// 8. Feeds read bytes through `Connection::feed_bytes`.
/// 9. Loops until `timeout` elapses or at least one event is ready.
///
/// Returns `Ok(Vec<DistEvent>)`. The batch may be empty when `timeout`
/// elapsed without inbound data, or when only the waker fired (a wake-only
/// poll returns an empty batch so the caller can drain its command queue).
/// The first observation of a terminal condition (dead-peer deadline, peer
/// drop, transport failure, malformed frame) returns a batch carrying
/// `DistEvent::Closed { .. }`. On later calls the dead-peer deadline check
/// runs before the closed-state check, so the error is `PeerNotResponding`
/// when the deadline has expired and `Closed` otherwise.
///
/// `wakeup_rx` is the read end of the wakeup descriptor from the owning
/// adapter. The readiness wait watches it alongside the socket so `wake()` calls
/// on the adapter's `PipeWaker` interrupt a blocked poll promptly.
pub fn poll<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
    wakeup_rx: std::os::unix::io::BorrowedFd<'_>,
    timeout: Duration,
) -> Result<Vec<DistEvent>, DriverError> {
    let deadline = deadline_after(timeout);

    loop {
        // Step 1: drain event queue.
        if !state.event_queue.is_empty() {
            let events: Vec<DistEvent> = state.event_queue.drain(..).collect();
            return Ok(events);
        }

        // Step 2: dead-peer detection.
        let now = state.tick.clock_now();
        if now > state.not_responding_at {
            // Emit PeerNotResponding BEFORE Closed so the lifecycle stream
            // distinguishes "peer went silent" from a clean TCP close.
            // The scope doc states "PeerNotResponding fires alongside the error";
            // OTP logs "Node ~p not responding" then shuts down (dist_util.erl:655-659).
            state.push_lifecycle(DistConnectionEvent::PeerNotResponding);
            return state.signal_closed_or_err(
                NodeDownReason::NetTickTimeout,
                DriverError::PeerNotResponding,
            );
        }

        // Terminal check: once closure has been published (and its events
        // drained above) the connection does no further transport I/O: no
        // flush, no tick, no read. Later polls report `Closed`; the typed
        // dead-peer error above keeps precedence.
        if state.closed_signaled {
            return Err(DriverError::Closed);
        }

        // Step 3: flush write buffer opportunistically.
        //
        // The socket is non-blocking, so this is a plain write: bytes the
        // socket refuses stay queued and `write_buf` is simply still
        // non-empty afterwards. No timeout arm -- an `Err` here is the
        // socket's own failure.
        if !state.write_buf.is_empty() {
            match try_flush_write_buf(&mut state.write_buf, transport) {
                Ok(()) => {
                    if state.write_buf.is_empty() {
                        state.note_write_drained();
                    }
                    // Sample recovery here too: a queue that shrank via this
                    // opportunistic flush must not stay stuck in the warned
                    // state until some later send happens to sample it.
                    state.check_backpressure();
                }
                Err(e) => {
                    // A flush failure on `write_buf` (which can hold queued
                    // user data, not just ticks) means the connection is
                    // dying: connection_closed, not send_net_tick_failed.
                    return state.signal_closed_or_err(
                        NodeDownReason::ConnectionClosed,
                        DriverError::Write { source: e },
                    );
                }
            }
        }

        // Step 4: tick if needed.
        //
        // Tick condition mirrors OTP's `need_to_tick` (dist_util.erl ~1231):
        //
        //   need_to_tick(_, _, 0, 0)      -> true  % nothing written, empty queue
        //   need_to_tick(_, _, 0, false)  -> true  % nothing written, empty queue
        //   need_to_tick(hidden, 0, _, _) -> true  % nothing read from hidden peer
        //   need_to_tick(_, _, _, _)      -> false
        //
        // The first two clauses: tick when nothing has been written (write_buf
        // empty). The third clause: tick a HIDDEN peer even during active writes
        // when nothing new has been read since the last tick -- because a hidden
        // node only generates ticks when it RECEIVES one (dist_util.erl ~1171).
        // Skipping the tick while writes are in flight is safe for visible peers
        // (they tick on their own schedule); for hidden peers it risks the hidden
        // node declaring erly dead before the writes complete.
        //
        // publish_type derives from `DFLAG_PUBLISHED` (dist_util.erl ~915-921):
        //   hidden = DFLAG_PUBLISHED not set in negotiated flags.
        use crate::DFlag;
        let tick_interval = state.tick.tick_interval();
        let now2 = state.tick.clock_now();
        let tick_due = now2.saturating_duration_since(state.last_write_at) >= tick_interval;
        let peer_is_hidden = !state.negotiated_flags.contains(DFlag::Published);
        let nothing_read_since_last_tick =
            state.bytes_received == state.bytes_received_at_last_tick;
        let should_tick = tick_due
            && (state.write_buf.is_empty() || (peer_is_hidden && nothing_read_since_last_tick));
        if should_tick {
            let tick_bytes = state
                .connection
                .as_mut()
                .ok_or(DriverError::Closed)?
                .send_tick();
            // The tick goes through `write_buf`, never straight to the socket.
            // The hidden-peer clause above lets `should_tick` fire while
            // `write_buf` still holds the unflushed tail of a frame; a direct
            // write would splice the tick's four bytes into the middle of that
            // frame's byte stream and desynchronise the peer's decoder. Going
            // through the queue also means a short write is accounted for
            // byte-exactly rather than re-queuing the whole tick.
            state.write_buf.extend_from_slice(&tick_bytes);
            state.pending_ticks = state.pending_ticks.saturating_add(1);
            match try_flush_write_buf(&mut state.write_buf, transport) {
                Ok(()) => {
                    // Advance the tick bookkeeping whether or not the bytes
                    // made it out: we already decided this interval needs a
                    // tick, and queuing it counts, so the condition must not
                    // re-fire on the very next loop iteration. The `ticks_sent`
                    // / `TickSent` completion is deferred to
                    // `note_write_drained` when the queue empties -- in this
                    // flush, or in a later partial flush's completion.
                    state.bytes_received_at_last_tick = state.bytes_received;
                    state.last_write_at = state.tick.clock_now();
                    state.note_write_drained();
                    state.check_backpressure();
                }
                Err(e) => {
                    // A dedicated keepalive-tick send failed. Thread the typed
                    // io::Error into the variant so callers see the cause at
                    // event-emission time (the Closed event) rather than having
                    // to poll a second time for a follow-up Err. The follow-up
                    // Err path (signal_closed_or_err's second parameter) records
                    // a synthesized sentinel; the variant source is the
                    // authoritative cause per ADR 0026.
                    let source: std::sync::Arc<dyn std::error::Error + Send + Sync + 'static> =
                        std::sync::Arc::new(e);
                    let follow_up = DriverError::Write {
                        source: io::Error::other(
                            "tick write failed; typed cause in NodeDownReason::SendNetTickFailed.source",
                        ),
                    };
                    return state.signal_closed_or_err(
                        NodeDownReason::SendNetTickFailed { source },
                        follow_up,
                    );
                }
            }
        }

        // Step 5: wait via poll(2) over the socket and the wakeup pipe.
        //
        // The readiness wait replaces the old `set_read_timeout` +
        // blocking-read pattern. Two fds are watched:
        //   - `transport.socket_fd()`: the TCP (or TLS-over-TCP) socket.
        //   - `wakeup_rx`: the wakeup descriptor from the owning adapter.
        //
        // `wake()` writes to the write end of the wakeup descriptor; the
        // wait returns immediately when the read end is readable, which lets
        // us drain the pipe and return empty so the caller can service
        // commands. The tick / dead-peer / outer-deadline timings are preserved:
        // The wait slice is capped at the next meaningful deadline.
        let now3 = Instant::now();
        let remaining = deadline.saturating_duration_since(now3);

        let socket_ready;
        let wakeup_ready;
        if remaining.is_zero() {
            // A zero timeout must still attempt one non-blocking transport
            // read, not only drain the decoded-event queue: callers use
            // `poll(Duration::ZERO)` for a final receive of bytes already
            // sitting in the OS receive buffer (the blocking RPC deadline
            // finalizer, mirroring gen.erl do_call's same-receive reply
            // arm). Skipping the read here would make that final receive
            // blind to a reply that landed in the kernel buffer but was
            // never handed to the decoder.
            socket_ready = true;
            wakeup_ready = false;
        } else {
            let until_dead = state.not_responding_at.saturating_duration_since(now3);

            // Wait slice: cap at the next meaningful deadline (outer caller
            // timeout / tick interval / next tick / dead-peer).
            // `poll_select_slice` handles the caller-timeout, tick-interval,
            // and next-tick caps; we add the dead-peer cap
            // so we wake up to fire PeerNotResponding on schedule. A 1 ms floor
            // prevents busy-spin when a deadline has just expired.
            let select_slice = state
                .poll_select_slice(now3, remaining)
                .min(until_dead)
                .max(Duration::from_millis(1));

            let socket_fd = transport.socket_fd();
            {
                // poll(2), not select(2): select cannot represent a
                // descriptor at or above FD_SETSIZE, and nix's `FdSet`
                // panics when handed one. A host process holding many
                // descriptors can legitimately land there, and this driver
                // must not unwind over a valid socket -- the same rationale
                // as `blocking::internal::wait_until`. EINTR and other poll
                // errors are treated as timeout: re-enter the loop which
                // will detect the deadline or the dead-peer timer on the
                // next step 2 check.
                use crate::blocking::waker::drain_wakeup;
                use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
                let mut fds = [
                    PollFd::new(socket_fd, PollFlags::POLLIN),
                    PollFd::new(wakeup_rx, PollFlags::POLLIN),
                ];
                let timeout = PollTimeout::try_from(select_slice).unwrap_or(PollTimeout::MAX);
                let _ = poll(&mut fds, timeout);
                // The transport fd is ready on POLLIN, POLLHUP, or POLLERR:
                // EOF (peer FIN) arrives as POLLIN | POLLHUP and is handled
                // by the Ok(0) read below, and an error-only wakeup must
                // reach the read so the typed transport error surfaces
                // instead of the driver parking on a dead socket. The
                // wakeup fd deliberately stays POLLIN-only: POLLHUP there
                // means all wakers were dropped, which must not read as a
                // wake or a dead waker would spin the loop.
                socket_ready = fds[0].revents().is_some_and(|r| {
                    r.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR)
                });
                wakeup_ready = fds[1]
                    .revents()
                    .is_some_and(|r| r.contains(PollFlags::POLLIN));
                if wakeup_ready {
                    drain_wakeup(wakeup_rx);
                }
            }
        }

        // Wakeup-only: the caller signalled us to stop waiting. Return empty
        // so the caller can drain its command queue. This is the interrupt path
        // that replaces the old 100 ms short-slice workaround in the pool tier.
        if wakeup_ready && !socket_ready {
            return Ok(Vec::new());
        }

        // Neither fd fired (wait timed out): check deadline and re-loop for
        // tick / dead-peer checks.
        if !socket_ready {
            if Instant::now() >= deadline {
                return Ok(Vec::new());
            }
            continue;
        }

        // Socket is ready: read. The socket is non-blocking, so this cannot
        // park even if the wait woke us spuriously -- no `SO_RCVTIMEO` guard
        // is needed, and none is installed.
        let n = match transport.read(&mut state.read_buf) {
            Ok(0) => {
                // Peer closed the TCP connection cleanly (sent TCP FIN).
                // Emit PeerClosed BEFORE Closed so the lifecycle stream
                // distinguishes a peer-initiated clean close from other causes.
                // Mirrors OTP's `{tcp_closed, Socket}` arm in con_loop
                // (dist_util.erl:671-672) which shuts down with `connection_closed`.
                state.push_lifecycle(DistConnectionEvent::PeerClosed {
                    reason: NodeDownReason::ConnectionClosed,
                });
                return state.signal_closed_or_err(
                    NodeDownReason::ConnectionClosed,
                    DriverError::Read {
                        source: io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "peer closed the connection",
                        ),
                    },
                );
            }
            Ok(n) => n,
            // Spurious readiness wake: it reported the socket readable but the
            // socket has nothing to hand us (a queued segment failed its
            // checksum; for TLS, a record arrived incomplete and rustls
            // consumed it without producing plaintext). Re-enter the loop; the
            // outer deadline check fires if this keeps repeating.
            //
            // `WouldBlock` explicitly, NOT `is_timeout_error`: on a
            // non-blocking socket the two errors that helper folds together
            // mean opposite things. `TimedOut` here is a real `ETIMEDOUT` --
            // the kernel gave up retransmitting and the connection is dead --
            // so it belongs in the arm below, where it closes the connection
            // instead of being retried until the net-tick deadline notices.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                if Instant::now() >= deadline {
                    return Ok(Vec::new());
                }
                continue;
            }
            Err(e) => {
                return state.signal_closed_or_err(
                    NodeDownReason::ConnectionClosed,
                    DriverError::Read { source: e },
                );
            }
        };

        // Step 6: feed bytes.
        //
        // `last_read_at` is bumped on ANY successful non-zero read.  OTP's
        // `send_tick` (dist_util.erl ~1195) resets the tick counter when the
        // OS-level byte count advances at all (`RDiff = R - Read; RDiff > 0`),
        // regardless of whether a complete dist frame has been decoded.  A peer
        // dripping a large message over a high-latency link keeps the OS byte
        // counter moving even though no frame decodes yet; erly must honour
        // the same invariant.
        //
        // `last_event_at` remains tied to decoded events (complete frames,
        // ticks) because it tracks application-layer activity, not transport
        // liveness.
        let clock_now = state.tick.clock_now();
        state.bytes_received += n as u64;
        state.last_read_at = clock_now;
        state.not_responding_at = dead_peer_deadline(clock_now, state.tick.net_ticktime);

        let events = state
            .connection
            .as_mut()
            .ok_or(DriverError::Closed)?
            .feed_bytes(&state.read_buf[..n]);

        if !events.is_empty() {
            state.last_event_at = Some(clock_now);
        }

        for event in events {
            match event {
                DistEvent::BadFrame { source } => {
                    // OTP folds a post-handshake decode failure into
                    // connection_closed (the connection process dies); the
                    // detecting poll returns the Closed batch and later
                    // polls report the generic closed error.
                    return state.signal_closed_or_err(
                        NodeDownReason::ConnectionClosed,
                        DriverError::DecodeAfterHandshake { source },
                    );
                }
                DistEvent::Tick => {
                    state.ticks_received += 1;
                    state.push_lifecycle(DistConnectionEvent::TickReceived);
                    state.event_queue.push_back(DistEvent::Tick);
                }
                DistEvent::Message(msg) => {
                    state.messages_received += 1;
                    state.event_queue.push_back(DistEvent::Message(msg));
                }
                other => {
                    state.event_queue.push_back(other);
                }
            }
        }

        if state.event_queue.is_empty() && Instant::now() >= deadline {
            return Ok(Vec::new());
        }
    }
}

/// Decide whether the outbound watermark refuses another message.
///
/// The decision has to be taken BEFORE the message reaches the codec.
/// `Connection::send` assigns atom-cache slots and rewrites atoms as
/// `ATOM_CACHE_REF` while it encodes, mutating the outbound `AtomCache` in
/// place with no rollback. Refusing after that point would leave our cache
/// claiming the peer has been taught atoms whose frame we then dropped, and
/// every later `ATOM_CACHE_REF` on the connection would resolve against a
/// table the peer does not have. The peer cannot recover from that; the
/// invariant is that the cache never advances for a frame we will not send.
///
/// Comparing the already-queued length against the limit (rather than the
/// post-append length) also matches OTP. `erts_dsig_prepare`
/// (`erts/emulator/beam/dist.c:3273-3284`) refuses a `nosuspend` send with
/// `ERTS_DSIG_PREP_WOULD_SUSPEND` on the `ERTS_DE_QFLG_BUSY` flag before the
/// term is encoded, and that flag is raised post-enqueue by
/// `qsize >= erts_dist_buf_busy_limit` (`dist.c:3649-3652`, cleared again at
/// `dist.c:4171`). So OTP's queue, like ours, may overshoot the limit by at
/// most one message.
fn watermark_refusal(state: &BlockingDistState) -> Option<DriverError> {
    let pending_bytes = state.write_buf.len();
    (pending_bytes >= state.tick.max_pending_writes_bytes)
        .then_some(DriverError::WriteBufferFull { pending_bytes })
}

/// Encode `msg` and queue the resulting bytes for transmission.
///
/// Attempts a best-effort non-blocking flush immediately. Bytes the OS does
/// not accept stay queued for the next `poll` call. Returns
/// `Err(WriteBufferFull)` if bytes are already queued up to
/// `TickConfig::max_pending_writes_bytes`; the buffer may overshoot that
/// limit by at most one message.
///
/// Returns `Err(Closed)` if `state.closed_signaled` is set (defense-in-depth;
/// `DistConnection::send` checks first, but callers that hold a raw
/// `BlockingDistState`, such as the TLS adapter, need the same guard).
pub fn send<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
    msg: DistMessage,
) -> Result<(), DriverError> {
    if state.closed_signaled {
        return Err(DriverError::Closed);
    }

    if let Some(err) = watermark_refusal(state) {
        return Err(err);
    }

    let conn = state.connection.as_mut().ok_or(DriverError::Closed)?;

    let bytes = conn
        .send(msg)
        .map_err(|source| DriverError::EncodeOnSend { source })?;

    maybe_hexdump_send(&bytes);

    state.write_buf.extend_from_slice(&bytes);
    state.messages_sent += 1;
    state.bytes_sent += bytes.len() as u64;

    // Best-effort flush. The socket is non-blocking; whatever it refuses
    // stays queued for the next `poll`.
    match try_flush_write_buf(&mut state.write_buf, transport) {
        Ok(()) => {
            if state.write_buf.is_empty() {
                state.note_write_drained();
            }
        }
        Err(e) => {
            // A terminal write failure kills the connection. Keep the typed
            // failure for this caller, but publish the closure transition once
            // so the guard above refuses later admission and the caller's next
            // poll observes the ordered `Closed` event -- the same transition
            // `poll`'s flush path publishes for the identical error.
            let err = DriverError::Write { source: e };
            state.mark_closed(NodeDownReason::ConnectionClosed);
            return Err(err);
        }
    }

    state.check_backpressure();

    Ok(())
}

/// Block until `msg` is fully written to the transport or `deadline` passes.
///
/// Waits for room under `TickConfig::max_pending_writes_bytes`, encodes the
/// message once, queues it, then loops flushing until the write buffer drains
/// or the deadline is reached. Returns `Err(Timeout { stage: Write })` if the
/// deadline expires -- either while waiting for room or while flushing.
///
/// The deadline is checked before any new output is admitted: a call whose
/// deadline has already passed encodes nothing. Once the message is admitted,
/// the first flush completion attempt succeeds even if the clock passed
/// during the final write; a flush that already blocked once (pending TLS
/// record output) is a retry, and a retry never starts after expiry, so the
/// send returns `Timeout { stage: Write }` with the bytes left in `write_buf`
/// and any events staged during the wait re-injected for the next `poll`.
///
/// A full write buffer is backpressure here, not a failure: unlike `send`,
/// this never returns `Err(WriteBufferFull)`. That mirrors OTP, where a
/// sender past `+zdbbl` is suspended and later resumed rather than failed;
/// only an explicit `nosuspend` send is refused outright.
///
/// Events already queued for the caller (or produced while this call waits)
/// are held in a local buffer and re-injected into `event_queue` in FIFO
/// order before every return, so the caller's next `poll` observes them
/// exactly as they would have arrived without the send. A `Closed` event in
/// a poll batch stops the wait and is re-queued with the rest; this call maps
/// that stop to `Err(Closed)`.
pub fn send_blocking<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
    wakeup_rx: std::os::unix::io::BorrowedFd<'_>,
    msg: DistMessage,
    deadline: Instant,
) -> Result<(), DriverError> {
    // A connection whose closure has already been signalled admits nothing:
    // the codec is still present here, so presence alone does not prove
    // liveness.
    if state.closed_signaled {
        return Err(DriverError::Closed);
    }

    // An already-expired deadline admits no new output at all.
    if Instant::now() >= deadline {
        return Err(DriverError::Timeout {
            stage: TimeoutStage::Write,
        });
    }

    // Hold the caller's inbound FIFO out of `event_queue` for the duration of
    // the wait. `poll` returns queued events before doing any transport work,
    // so without this drain a batch staged by the handshake would make every
    // internal poll return instantly and this wait would spin on the same
    // events without ever driving the blocked write.
    let mut pending_events: Vec<DistEvent> = state.event_queue.drain(..).collect();
    let mut batch_closed = false;

    // Wait out the watermark rather than failing on it. OTP suspends a sender
    // whose distribution queue is over `+zdbbl` instead of returning an error
    // to it: `erts_dsig_send` calls `erts_suspend` on the `ERTS_DE_QFLG_BUSY`
    // flag (`erts/emulator/beam/dist.c:3684-3697`) and the process is resumed
    // once the queue drops back below the limit (`dist.c:4165-4177`). Only the
    // explicit `nosuspend` send refuses outright, which is what plain `send`
    // does here. `poll` flushes the write buffer opportunistically, so this
    // loop is what makes room.
    //
    // The check must also precede the encode for the reason in
    // `watermark_refusal`: `Connection::send` advances the outbound atom cache
    // with no rollback.
    while watermark_refusal(state).is_some() {
        if Instant::now() >= deadline {
            reinject_pending_events(state, &mut pending_events);
            return Err(DriverError::Timeout {
                stage: TimeoutStage::Write,
            });
        }
        let poll_dur = state
            .tick
            .poll_interval
            .min(deadline.saturating_duration_since(Instant::now()));
        let events = match poll(state, transport, wakeup_rx, poll_dur) {
            Ok(events) => events,
            Err(e) => {
                reinject_pending_events(state, &mut pending_events);
                return Err(e);
            }
        };
        if append_poll_events(&mut pending_events, events) {
            batch_closed = true;
            break;
        }
    }

    if batch_closed {
        reinject_pending_events(state, &mut pending_events);
        return Err(DriverError::Closed);
    }

    // Re-check the deadline after the watermark wait: the final internal poll
    // may have made room right as the budget elapsed, and an expired call must
    // not encode a new frame or advance the outbound atom cache.
    if Instant::now() >= deadline {
        reinject_pending_events(state, &mut pending_events);
        return Err(DriverError::Timeout {
            stage: TimeoutStage::Write,
        });
    }

    // Encode once.
    let conn = match state.connection.as_mut() {
        Some(conn) => conn,
        None => {
            reinject_pending_events(state, &mut pending_events);
            return Err(DriverError::Closed);
        }
    };
    let bytes = match conn.send(msg) {
        Ok(bytes) => bytes,
        Err(source) => {
            reinject_pending_events(state, &mut pending_events);
            return Err(DriverError::EncodeOnSend { source });
        }
    };

    maybe_hexdump_send(&bytes);

    state.write_buf.extend_from_slice(&bytes);
    state.messages_sent += 1;
    state.bytes_sent += bytes.len() as u64;
    state.check_backpressure();

    // Flush loop.
    //
    // The socket is non-blocking, so an incomplete write is pending output
    // rather than an error. Each pass flushes what the socket accepts from
    // `write_buf`; once it drains, the transport flush completes any output
    // still held inside the transport (TLS records). The loop owns
    // `deadline`, polling for capacity between passes until both finish or
    // the deadline expires.
    let mut flush_retry_pending = false;
    loop {
        if state.connection.is_none() {
            reinject_pending_events(state, &mut pending_events);
            return Err(DriverError::Closed);
        }

        if let Err(source) = try_flush_write_buf(&mut state.write_buf, transport) {
            reinject_pending_events(state, &mut pending_events);
            state.mark_closed(NodeDownReason::ConnectionClosed);
            return Err(DriverError::Write { source });
        }

        state.check_backpressure();

        if state.write_buf.is_empty() {
            // A blocked flush makes the next attempt a retry: gate it on the
            // deadline before running it. The FIRST completion attempt after
            // the plaintext queue drains is exempt (a flush that finishes the
            // queue succeeds even if the clock passed during the final
            // write), but once a retry is pending an expired send fails.
            if flush_retry_pending && Instant::now() >= deadline {
                reinject_pending_events(state, &mut pending_events);
                return Err(DriverError::Timeout {
                    stage: TimeoutStage::Write,
                });
            }
            // The plaintext queue drained. rustls's `Stream::write` returns
            // the plaintext-accepted count and deliberately discards the
            // underlying record-layer I/O result ("callers will learn of
            // permanent errors on the next call", rustls 0.23 stream.rs), so
            // a flush is required before reporting socket-write success: it
            // drives the record bytes still inside the TLS layer onto the
            // socket and surfaces a swallowed transport error now instead of
            // on a later call. Plain TCP flush is a no-op. `WouldBlock` on
            // the non-blocking socket means record output is still pending:
            // the send stays inside this deadline loop and retries the flush
            // after each poll slice, never starting a retry after expiry, so
            // success is only reported once the TLS layer has actually
            // drained within the deadline (the TLS adapter's send_blocking
            // contract promises the socket, not the queue), or
            // `Timeout { Write }` at expiry.
            match transport.flush() {
                Ok(()) => {
                    state.note_write_drained();
                    reinject_pending_events(state, &mut pending_events);
                    return Ok(());
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    // Pending record output: the next flush attempt is a
                    // RETRY that waits for socket capacity, and must not run
                    // after expiry (a peer freeing capacity at expiry must
                    // not turn an expired send into success).
                    flush_retry_pending = true;
                }
                Err(e) => {
                    reinject_pending_events(state, &mut pending_events);
                    state.mark_closed(NodeDownReason::ConnectionClosed);
                    return Err(DriverError::Write { source: e });
                }
            }
        }

        if Instant::now() >= deadline {
            reinject_pending_events(state, &mut pending_events);
            return Err(DriverError::Timeout {
                stage: TimeoutStage::Write,
            });
        }

        // Partial flush; poll for a short slice to let the socket drain and to
        // propagate connection-down signals immediately rather than spinning
        // to the write deadline. OTP's con_loop exits on `not_responding`
        // without waiting (dist_util.erl ~655-659).
        let poll_dur = state
            .tick
            .poll_interval
            .min(deadline.saturating_duration_since(Instant::now()));
        let events = match poll(state, transport, wakeup_rx, poll_dur) {
            Ok(events) => events,
            Err(e) => {
                reinject_pending_events(state, &mut pending_events);
                return Err(e);
            }
        };
        if append_poll_events(&mut pending_events, events) {
            reinject_pending_events(state, &mut pending_events);
            return Err(DriverError::Closed);
        }
    }
}

/// Append a `send_blocking` poll batch to the caller's held FIFO, reporting
/// whether the batch carried the terminal `Closed` event.
///
/// `poll` drains `event_queue` before returning, so pushing each event onto
/// `pending_events` preserves FIFO order for the re-injection at return.
fn append_poll_events(pending_events: &mut Vec<DistEvent>, events: Vec<DistEvent>) -> bool {
    let mut closed = false;
    for event in events {
        if matches!(event, DistEvent::Closed { .. }) {
            closed = true;
        }
        pending_events.push(event);
    }
    closed
}

/// Re-inject `send_blocking`'s held events into `event_queue` in FIFO order.
///
/// The caller's next `poll` observes them exactly as they would have arrived
/// without the send: previously staged events first, then events produced
/// while the send was waiting, in original order.
fn reinject_pending_events(state: &mut BlockingDistState, pending_events: &mut Vec<DistEvent>) {
    for event in pending_events.drain(..).rev() {
        state.event_queue.push_front(event);
    }
}

/// Build the `(from_pid, tag_ref)` identity for a health-check probe from a
/// connection's incarnation slice and a per-call counter.
///
/// Factored out so the uniqueness property is unit-testable without a live
/// connection. `instance` is the connection's [`BlockingDistState::instance`]
/// (unique across connections); `counter` is a per-call value (unique within
/// the connection). The pid's `id`/`serial` split the 64-bit instance; the
/// reference's first two id words carry the counter and the third carries the
/// instance with its high bit forced on (kept non-zero so `Ref::new`'s
/// zero-stripping cannot collapse it). Mirrors `crate::rpc`'s `Rpc::new` /
/// `fresh_ref`.
///
/// Uniqueness is pairwise across instances, not anchored away from zero: the
/// first connection (`instance == 0`) does get `<node.0.0>` -- the same shape
/// the old fixed code gave *every* connection -- but no other connection
/// shares it, which is the property that matters.
fn probe_identity(
    local: &erly_symbols::Atom,
    creation: u32,
    instance: u64,
    counter: u64,
) -> (erly_symbols::Pid, erly_symbols::Ref) {
    use erly_symbols::{Pid, Ref};

    let from_pid = Pid::new(
        local.clone(),
        instance as u32,
        (instance >> 32) as u32,
        creation,
    );
    let ref_instance_word = (instance as u32) | 0x8000_0000;
    let tag_ref = Ref::new(
        local.clone(),
        creation,
        &[counter as u32, (counter >> 32) as u32, ref_instance_word],
    )
    .expect("ids slice has length 3");
    (from_pid, tag_ref)
}

/// Send a health-check probe to the peer's `rex` server and wait for a reply.
///
/// Sends a `{$gen_call, {FromPid, Tag}, {call, erlang, node, [], user}}`
/// `RegSend` to `rex` and polls for the matching reply within `timeout`.
///
/// Returns the elapsed round-trip time on success. Success requires the
/// correlated reply body to be exactly the clean `erlang:node/0` result --
/// the peer's node name atom. A correctly-addressed `{badrpc, _}` (the rex
/// worker failed) or any other body is a `HealthCheckMismatch`.
pub fn health_check<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
    wakeup_rx: std::os::unix::io::BorrowedFd<'_>,
    timeout: Duration,
) -> Result<Duration, DriverError> {
    use erly_etf::Term;
    use erly_symbols::Atom;

    let deadline = deadline_after(timeout);
    let start = Instant::now();

    // Build a local atom for our node name so the reply is addressed back to
    // us over the dist connection, not to the peer's own node.
    //
    // `NodeName::parse` (erly-symbols) caps total length at 255 codepoints
    // (`node_name.rs:122-124`), and `Atom::from_str` only rejects > 255
    // codepoints (`atom.rs:142-149`). A `NodeName` therefore round-trips
    // through `Atom` by construction; this expect documents the invariant
    // rather than masking it with a fabricated `nonode@nohost` fallback
    // that would break legacy-peer reply matching at `Send { to: self_pid }`.
    let local_atom: Atom = state
        .local_node_name
        .to_string()
        .parse()
        .expect("NodeName roundtrips through Atom by construction (255-codepoint cap)");
    // The probe runs `erlang:node/0` on the peer, so a clean reply body is
    // exactly the peer's node name atom; keep it for the reply validation
    // below. Same round-trip invariant as `local_atom` above.
    let peer_atom: Atom = state
        .peer_info
        .name
        .to_string()
        .parse()
        .expect("NodeName roundtrips through Atom by construction (255-codepoint cap)");
    let creation = state.local_creation;
    // Synthesise a from-pid / tag-ref unique across connections (this
    // connection's incarnation slice) and across calls (the message counter),
    // so the probe identity is faithful to a real node rather than a fixed
    // `<node.0.0>`. See `probe_identity`.
    let counter = state.messages_sent.wrapping_add(1);
    let (from_pid, ref_id) = probe_identity(&local_atom, creation, state.instance, counter);

    let rex_atom: Atom = "rex".parse().expect("static valid atom");
    let call_atom: Atom = "call".parse().expect("static valid atom");
    let erlang_atom: Atom = "erlang".parse().expect("static valid atom");
    let node_atom: Atom = "node".parse().expect("static valid atom");
    // Group leader for the rex `{call, M, F, A, Gleader}` worker. `rex`'s
    // `set_group_leader/1` (`rpc.erl`) accepts only a pid,
    // `{send_stdout_to_caller, _}`, or the atom `user`; anything else (the
    // `none` this previously sent) is a `function_clause` that crashes the
    // spawned worker on every probe -- the probe then "succeeds" only because
    // the receive loop accepts the resulting DOWN-driven `badrpc` reply as any
    // inbound message. `user` is OTP's documented "no IO wanted" choice (used
    // by hidden C nodes) and is robust to `user` being unregistered (it falls
    // back to `proxy_user/0`), so the worker runs `erlang:node/0` cleanly and
    // replies with the real result. We do not own a real local pid to offer.
    let user_atom: Atom = "user".parse().expect("static valid atom");
    let gen_call_atom: Atom = "$gen_call".parse().expect("static valid atom");
    let alias_atom: Atom = "alias".parse().expect("static valid atom");

    // OTP-canonical gen:call Tag is the improper list `[alias|Mref]`
    // (gen.erl:251-262). The receive loop below matches the reply against
    // this exact alias, so the Tag must be the real shape.
    //
    // Keep copies of the alias ref, our pid, and the `alias` atom: the probe
    // term consumes the originals, and the reply matcher needs them.
    let expected_alias = ref_id.clone();
    let probe_self_pid = from_pid.clone();
    let alias_atom_match = alias_atom.clone();
    let tag = Term::List {
        elements: vec![Term::Atom(alias_atom)],
        tail: Box::new(Term::Reference(ref_id)),
    };

    // {$gen_call, {FromPid, [alias|Mref]}, {call, erlang, node, [], user}}
    let probe = Term::Tuple(vec![
        Term::Atom(gen_call_atom),
        Term::Tuple(vec![Term::Pid(from_pid.clone()), tag]),
        Term::Tuple(vec![
            Term::Atom(call_atom),
            Term::Atom(erlang_atom),
            Term::Atom(node_atom),
            Term::Nil,
            Term::Atom(user_atom),
        ]),
    ]);

    let msg = DistMessage::RegSend {
        from: from_pid,
        to_name: rex_atom,
        message: probe,
        trace_token: None,
    };

    send(state, transport, msg)?;

    // Buffer for application messages that arrive during the probe window
    // but are NOT the probe reply.  These are re-injected into the
    // connection's inbound queue before every return so the caller's
    // next `poll()` delivers them in original FIFO order.
    let mut non_probe_buf: Vec<DistEvent> = Vec::new();

    // Prepend `non_probe_buf` into `state.event_queue` in FIFO order.
    // After this call `non_probe_buf` should be considered consumed.
    let reinject = |state: &mut BlockingDistState, buf: Vec<DistEvent>| {
        for e in buf.into_iter().rev() {
            state.event_queue.push_front(e);
        }
    };

    // Poll for the reply.
    loop {
        if Instant::now() >= deadline {
            reinject(state, non_probe_buf);
            return Err(DriverError::Timeout {
                stage: TimeoutStage::HealthCheck,
            });
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let poll_dur = state.tick.poll_interval.min(remaining);
        // Re-inject the accepted messages on the error exit too: a second
        // closure error means the close event was already published on an
        // earlier batch, and the caller's next poll must still observe what
        // the probe window accepted.
        let events = match poll(state, transport, wakeup_rx, poll_dur) {
            Ok(events) => events,
            Err(e) => {
                reinject(state, non_probe_buf);
                return Err(e);
            }
        };

        let mut events_iter = events.into_iter();
        while let Some(event) = events_iter.next() {
            match event {
                DistEvent::Message(msg) => {
                    // Only *our* probe's reply counts as health evidence -- a
                    // reply addressed to this probe's alias. Accepting any
                    // inbound message (the prior behaviour) let unrelated
                    // traffic, and even a crashed-worker `badrpc` reply,
                    // masquerade as success. Unrelated messages are buffered;
                    // we keep polling for the matching reply.
                    if let Some(reply) =
                        health_reply_term(&msg, &expected_alias, &probe_self_pid, &alias_atom_match)
                    {
                        // rex replied to *our* probe, but the body must still
                        // be the clean `erlang:node/0` result: the peer's node
                        // name atom. A `{badrpc, Reason}` means the rex worker
                        // failed (system_limit on spawn, code_server crash,
                        // node going down mid-call), and any other body means
                        // the reply is not what this probe asked for. Surfacing
                        // either as health success is the exact masquerade the
                        // alias filter was meant to prevent. Treat both as a
                        // mismatch.
                        let result = if crate::rpc::is_badrpc(reply).is_some() {
                            Err(DriverError::HealthCheckMismatch)
                        } else if matches!(reply, Term::Atom(node) if node == &peer_atom) {
                            Ok(start.elapsed())
                        } else {
                            Err(DriverError::HealthCheckMismatch)
                        };
                        // Preserve any events in the current batch that follow
                        // the probe reply, then re-inject everything in order.
                        for e in events_iter {
                            non_probe_buf.push(e);
                        }
                        reinject(state, non_probe_buf);
                        return result;
                    } else {
                        // Not our probe reply -- preserve for the caller.
                        non_probe_buf.push(DistEvent::Message(msg));
                    }
                }
                DistEvent::Tick => {} // ticks are not application messages
                DistEvent::BadFrame { .. } => {
                    // `poll` intercepts BadFrame via signal_closed_or_err and
                    // converts it to DistEvent::Closed before this arm is
                    // reached. Unreachable in practice; retained defensively.
                    // Custody still holds: everything accepted so far, this
                    // event, and the batch tail are re-injected in order.
                    non_probe_buf.push(event);
                    for e in events_iter {
                        non_probe_buf.push(e);
                    }
                    reinject(state, non_probe_buf);
                    return Err(DriverError::HealthCheckMismatch);
                }
                DistEvent::Closed { .. } => {
                    // The connection is dead. Preserve custody: messages
                    // accepted earlier in the probe window, the close event
                    // itself, and any batch tail are re-injected in FIFO
                    // order so the caller's next `poll` observes the
                    // application events plus one attributable closure.
                    non_probe_buf.push(event);
                    for e in events_iter {
                        non_probe_buf.push(e);
                    }
                    reinject(state, non_probe_buf);
                    return Err(DriverError::Closed);
                }
                // Fragment frames: DFLAG_FRAGMENTS not negotiated by erly v0.1.
                // Skipped non-fatally; no probe reply to extract.
                DistEvent::FragmentFrame { .. } => {}
            }
        }
    }
}

/// If `msg` is the rex reply to a health-check probe tagged with
/// `[alias | expected_alias]`, return the inner `Reply` term; otherwise `None`.
///
/// Recognises the reply the same ways `crate::rpc`'s `on_event` does: the
/// modern `DOP_ALTACT_SIG_SEND` (op 37) alias reply a `DFLAG_ALTACT_SIG`-aware
/// peer sends, the canonical `DOP_ALIAS_SEND` (op 33) a pre-ALTACT alias-aware
/// peer sends, and the legacy pid-addressed shape a pre-alias peer would use.
/// In every case the reply payload is the canonical `{[alias|Mref], Reply}`
/// 2-tuple (mirroring `crate::rpc`'s `correlate_alias_reply`); the returned term
/// is the inner `Reply`, which the caller inspects (e.g. via `is_badrpc`) to
/// distinguish a clean `erlang:node/0` result from a `{badrpc, _}` failure.
/// Returning the body -- rather than a bare bool -- is what lets the probe
/// reject a `badrpc` reply that is correctly addressed to our alias but
/// reports a crashed rex worker.
///
/// Which alias op the peer uses depends on the negotiated flags: OTP 28+ with
/// `DFLAG_ALTACT_SIG` (the modern default) routes the alias reply via op 37;
/// an OTP 24-27 alias-aware peer uses op 33. The legacy `Send` / `SendSender`
/// arm only matters for peers older than OTP 24.
fn health_reply_term<'a>(
    msg: &'a DistMessage,
    expected_alias: &erly_symbols::Ref,
    self_pid: &erly_symbols::Pid,
    alias_atom: &erly_symbols::Atom,
) -> Option<&'a erly_etf::Term> {
    use crate::AltactTarget;

    match msg {
        // Modern OTP-28+ alias reply: ALTACT_SIG_SEND (op 37) to our alias.
        DistMessage::AltactSigSend {
            to: AltactTarget::Alias(alias),
            is_exit: false,
            payload,
            ..
        } if alias == expected_alias => alias_mref_reply(payload, expected_alias, alias_atom),
        // OTP-24+ alias reply: ALIAS_SEND addressed to our alias.
        DistMessage::AliasSend { alias, message, .. } if alias == expected_alias => {
            alias_mref_reply(message, expected_alias, alias_atom)
        }
        // Legacy pre-alias peer: a pid-addressed Send / SendSender carrying
        // `{[alias|Mref], Reply}`.
        DistMessage::Send { to, message, .. } | DistMessage::SendSender { to, message, .. }
            if to == self_pid =>
        {
            alias_mref_reply(message, expected_alias, alias_atom)
        }
        _ => None,
    }
}

/// Extract the inner `Reply` from a canonical `{[alias|Mref], Reply}` payload,
/// confirming the `[alias|Mref]` tag references `expected_alias`. Mirrors
/// `crate::rpc`'s `correlate_alias_reply` body check.
fn alias_mref_reply<'a>(
    message: &'a erly_etf::Term,
    expected_alias: &erly_symbols::Ref,
    alias_atom: &erly_symbols::Atom,
) -> Option<&'a erly_etf::Term> {
    use erly_etf::Term;

    let Term::Tuple(elements) = message else {
        return None;
    };
    if elements.len() != 2 {
        return None;
    }
    let Term::List {
        elements: head,
        tail,
    } = &elements[0]
    else {
        return None;
    };
    if head.len() == 1
        && matches!(&head[0], Term::Atom(a) if a == alias_atom)
        && matches!(tail.as_ref(), Term::Reference(r) if r == expected_alias)
    {
        Some(&elements[1])
    } else {
        None
    }
}

/// Flush pending writes and close the connection gracefully.
///
/// Best-effort: tries to flush queued writes, then calls `shutdown_write`.
/// A flush that cannot complete drops the residual; the returned error
/// (if any) is the `shutdown_write` failure.
/// `Drop` impls call this and discard errors; the explicit `close` method on
/// `DistConnection` surfaces it.
pub fn close<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
) -> Result<(), DriverError> {
    // Discard the connection state machine; it has no cleanup.
    let _ = state.connection.take();

    // Emit the lifecycle close transition so a caller polling after `close`
    // observes a typed `DistEvent::Closed` rather than only a bare
    // `Err(Closed)`. Idempotent on `closed_signaled` so a connection torn
    // down by the peer (poll already signalled) is not double-reported when
    // the caller then calls `close`. A local graceful close maps to OTP's
    // `connection_closed` nodedown reason.
    state.mark_closed(NodeDownReason::ConnectionClosed);

    if !state.write_buf.is_empty() {
        // Best-effort bounded flush. The socket is non-blocking, so the drain
        // is a write / `poll(2)`-for-writable loop against a deadline rather
        // than a blocking `write_all` under a temporary 1 s `SO_SNDTIMEO`.
        // Same budget, and unlike `write_all` a short write leaves the
        // unwritten tail addressed rather than silently dropped.
        let deadline = deadline_after(CLOSE_FLUSH_TIMEOUT);
        loop {
            if try_flush_write_buf(&mut state.write_buf, transport).is_err() {
                break;
            }
            if state.write_buf.is_empty() {
                state.note_write_drained();
                break;
            }
            let writable = {
                let fd = transport.socket_fd();
                wait_writable_until(fd, deadline)
            };
            // Deadline reached, or the wait itself failed: give up on the
            // residual. Close is best-effort by contract.
            if !matches!(writable, Ok(true)) {
                break;
            }
        }
        state.write_buf.clear();
        state.pending_ticks = 0;
    } else {
        state.pending_ticks = 0;
    }

    transport
        .shutdown_write()
        .map_err(|source| DriverError::Write { source })
}

#[cfg(test)]
mod tests {
    use super::{
        BlockingDistState, DriverError, close, health_check, health_reply_term, poll,
        probe_identity, send, send_blocking, try_flush_write_buf,
    };
    use crate::blocking::clock::ClockSource;
    use crate::blocking::events::{DistConnectionEvent, TimeoutStage};
    use crate::blocking::tick::TickConfig;
    use crate::blocking::transport::BlockingTransport;
    use crate::{Connection, DFlag, DFlags, DistEvent, DistMessage, PeerInfo};
    use bytes::BytesMut;
    use erly_etf::Term;
    use erly_symbols::{Atom, NodeName, Pid, Ref};
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::io;
    use std::os::unix::io::AsFd;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn local() -> Atom {
        "me@127.0.0.1".parse().expect("valid atom")
    }

    // -----------------------------------------------------------------------
    // Shared test infrastructure
    // -----------------------------------------------------------------------

    /// A controllable clock for injecting into `TickConfig`.
    ///
    /// Tests drive time forward by calling `advance(delta)` rather than
    /// sleeping; the driver reads time through `TickConfig::clock_now()`.
    #[derive(Clone)]
    struct FakeClock {
        now: Arc<Mutex<Instant>>,
    }

    impl FakeClock {
        fn new(now: Instant) -> (Self, Arc<Mutex<Instant>>) {
            let shared = Arc::new(Mutex::new(now));
            (
                Self {
                    now: shared.clone(),
                },
                shared,
            )
        }

        fn advance(shared: &Arc<Mutex<Instant>>, delta: Duration) {
            *shared.lock().unwrap() += delta;
        }
    }

    impl ClockSource for FakeClock {
        fn now(&self) -> Instant {
            *self.now.lock().unwrap()
        }
    }

    // -----------------------------------------------------------------------
    // Test wakeup pipes
    // -----------------------------------------------------------------------

    /// Create a `WakeupPipe` to pass as `wakeup_rx` in test poll/send_blocking
    /// calls. The rx end is what the driver watches; the tx end is dropped here
    /// because the wakeup semantics tests live in
    /// tests/suite/blocking_waker.rs and tests/suite/tls_blocking_waker.rs.
    fn test_wakeup_pipe() -> crate::blocking::waker::WakeupPipe {
        crate::blocking::waker::WakeupPipe::new().expect("wakeup pipe allocation")
    }

    // -----------------------------------------------------------------------
    // Fake socket fd -- pre-signaled pipe for scripted transports
    // -----------------------------------------------------------------------

    /// A pre-signaled socketpair read end.
    ///
    /// The write end has a single byte written to it at construction so the
    /// read end is always "readable" from the readiness wait's perspective.
    /// This lets the driver's poll(2) immediately return the socket as ready in tests, after
    /// which the scripted transport's `read()` impl returns the programmed data
    /// (or a timeout error when the queue is exhausted).
    ///
    /// The underlying byte is never consumed by `transport.read()` (which reads
    /// from the scripted queue, not the actual fd), so the readiness wait sees
    /// the fd as readable on every loop iteration. That is fine for test
    /// correctness: tests that want the wait to block use the short outer
    /// deadlines in `poll`.
    struct FakeSocketFd {
        rx: std::os::unix::io::OwnedFd,
        // Write end kept alive so the rx is never EOF-closed.
        #[allow(dead_code)]
        tx: std::os::unix::io::OwnedFd,
    }

    impl FakeSocketFd {
        fn new() -> Self {
            use nix::sys::socket::{AddressFamily, SockFlag, SockType, socketpair};
            let (rx, tx) = socketpair(
                AddressFamily::Unix,
                SockType::Stream,
                None,
                SockFlag::SOCK_CLOEXEC,
            )
            .expect("FakeSocketFd socketpair");
            // Write one byte so the rx is always readable.
            let _ = nix::unistd::write(tx.as_fd(), &[1u8]);
            Self { rx, tx }
        }

        fn borrow(&self) -> std::os::unix::io::BorrowedFd<'_> {
            use std::os::unix::io::AsFd;
            self.rx.as_fd()
        }
    }

    // -----------------------------------------------------------------------
    // ScriptedTransport
    // -----------------------------------------------------------------------

    /// A scripted `BlockingTransport` for driver unit tests.
    ///
    /// Reads return queued byte slices one at a time. Writes and flushes are
    /// accepted in full by default; the `write_*`, `max_write_len`,
    /// `fail_after_bytes`, and `flush_*` fields script hard failures,
    /// `WouldBlock`, and partial progress instead. `set_nonblocking` and
    /// `shutdown_write` are no-ops. `socket_fd` returns a pre-signaled socket
    /// fd so the driver's readiness wait always returns the socket as ready
    /// without blocking.
    struct ScriptedTransport {
        /// Bytes to return from successive `read` calls. Each `read`
        /// returns at most one entry from the front of the queue.
        read_queue: RefCell<VecDeque<io::Result<Vec<u8>>>>,
        /// Accumulated written bytes (for assertions on tick emission).
        written: RefCell<Vec<u8>>,
        /// Whether every `write` call fails hard with `BrokenPipe`.
        write_fail: bool,
        /// Whether `write` calls (try_flush) should report `WouldBlock`.
        write_would_block_all: bool,
        /// When set, accept at most this many bytes before one `WouldBlock`.
        max_write_len: Option<usize>,
        /// Once this many bytes have been accepted in total, every further
        /// write fails hard with `BrokenPipe`.
        fail_after_bytes: Option<usize>,
        /// Cleared after each `max_write_len`-limited write; the next write
        /// then reports one `WouldBlock` and sets it again.
        write_ready: bool,
        /// Whether `flush` fails hard (models a TLS record-layer error the
        /// transport `write` swallowed, which `send_blocking` surfaces on
        /// its post-drain flush).
        flush_fail: bool,
        /// Whether `flush` reports `WouldBlock` on every call (TLS record
        /// output that never drains; `send_blocking` must time out, not
        /// succeed).
        flush_would_block: bool,
        /// Whether only the FIRST `flush` reports `WouldBlock` (record output
        /// that drains after one retry).
        flush_would_block_once: bool,
        /// Until which instant every `flush` reports `WouldBlock` (record
        /// output that frees exactly when the caller's deadline has passed).
        flush_would_block_until: Option<Instant>,
        /// Number of `flush` calls observed, so tests can distinguish a
        /// completing retry from a send that returned before flushing.
        flush_calls: usize,
        /// Pre-signaled socket so the readiness wait immediately sees it as ready.
        fake_fd: FakeSocketFd,
    }

    impl ScriptedTransport {
        /// No reads queued, writes succeed.
        fn idle() -> Self {
            Self {
                read_queue: RefCell::new(VecDeque::new()),
                written: RefCell::new(Vec::new()),
                write_fail: false,
                write_would_block_all: false,
                max_write_len: None,
                fail_after_bytes: None,
                write_ready: true,
                flush_fail: false,
                flush_would_block: false,
                flush_would_block_once: false,
                flush_would_block_until: None,
                flush_calls: 0,
                fake_fd: FakeSocketFd::new(),
            }
        }

        /// Queue a single successful read that returns `bytes`.
        fn with_read(bytes: Vec<u8>) -> Self {
            let mut q = VecDeque::new();
            q.push_back(Ok(bytes));
            // After the scripted bytes, any further reads timeout.
            Self {
                read_queue: RefCell::new(q),
                written: RefCell::new(Vec::new()),
                write_fail: false,
                write_would_block_all: false,
                max_write_len: None,
                fail_after_bytes: None,
                write_ready: true,
                flush_fail: false,
                flush_would_block: false,
                flush_would_block_once: false,
                flush_would_block_until: None,
                flush_calls: 0,
                fake_fd: FakeSocketFd::new(),
            }
        }

        fn partial_writes(max_write_len: usize) -> Self {
            Self {
                max_write_len: Some(max_write_len),
                ..Self::idle()
            }
        }

        /// Every write reports `WouldBlock`, so queued bytes never drain.
        /// Models a peer that has stopped reading (a full send buffer).
        fn write_stalled() -> Self {
            Self {
                write_would_block_all: true,
                ..Self::idle()
            }
        }
    }

    impl io::Read for ScriptedTransport {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut q = self.read_queue.borrow_mut();
            match q.pop_front() {
                Some(Ok(bytes)) => {
                    let n = bytes.len().min(buf.len());
                    buf[..n].copy_from_slice(&bytes[..n]);
                    Ok(n)
                }
                Some(Err(e)) => Err(e),
                None => {
                    // No more scripted reads. `WouldBlock`, not `TimedOut`:
                    // the driver's socket is non-blocking, so "nothing to
                    // read right now" is EAGAIN. `TimedOut` on that path is a
                    // real ETIMEDOUT and closes the connection -- which is
                    // what `read_etimedout_closes_the_connection` asserts.
                    Err(io::Error::from(io::ErrorKind::WouldBlock))
                }
            }
        }
    }

    impl io::Write for ScriptedTransport {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.write_fail {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            if self
                .fail_after_bytes
                .is_some_and(|limit| self.written.borrow().len() >= limit)
            {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            if self.write_would_block_all {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            if !self.write_ready {
                self.write_ready = true;
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            let len = self
                .max_write_len
                .map_or(buf.len(), |limit| buf.len().min(limit));
            if self.max_write_len.is_some() {
                self.write_ready = false;
            }
            self.written.borrow_mut().extend_from_slice(&buf[..len]);
            Ok(len)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flush_calls += 1;
            if self.flush_fail {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "scripted flush failure",
                ));
            }
            if self.flush_would_block_once {
                self.flush_would_block_once = false;
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            if let Some(until) = self.flush_would_block_until
                && Instant::now() < until
            {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            if self.flush_would_block {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            Ok(())
        }
    }

    impl BlockingTransport for ScriptedTransport {
        fn set_nonblocking(&mut self, _nonblocking: bool) -> io::Result<()> {
            Ok(())
        }

        fn shutdown_write(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn socket_fd(&self) -> std::os::unix::io::BorrowedFd<'_> {
            self.fake_fd.borrow()
        }
    }

    /// Build a minimal `BlockingDistState` with an injectable clock.
    ///
    /// `peer_flags` are the negotiated flags; pass flags WITH `Published`
    /// for a visible peer, WITHOUT for a hidden peer.
    fn make_state(peer_flags: DFlags, clock: FakeClock, now: Instant) -> BlockingDistState {
        let connection = Connection::establish(peer_flags, 1, 7);
        let peer_info = PeerInfo {
            name: NodeName::parse("peer@127.0.0.1").expect("valid"),
            creation: 7,
        };
        let tick = TickConfig {
            net_ticktime: Duration::from_millis(200),
            tick_intensity: 4,
            poll_interval: Duration::from_millis(5),
            max_pending_writes_bytes: 16 * 1024 * 1024,
            clock_source: Some(Arc::new(clock)),
            ..Default::default()
        };
        BlockingDistState::new(
            connection,
            peer_info,
            peer_flags,
            tick,
            now,
            NodeName::parse("local@127.0.0.1").expect("valid"),
            1,
        )
    }

    #[test]
    fn repeated_partial_flushes_preserve_the_exact_unwritten_suffix() {
        let payload = (0_u8..17).collect::<Vec<_>>();
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&payload);
        let mut transport = ScriptedTransport::partial_writes(3);

        let mut consumed = 0;
        while !buf.is_empty() {
            let result = try_flush_write_buf(&mut buf, &mut transport);
            let flushed = (payload.len() - consumed).min(3);
            consumed += flushed;
            assert_eq!(&buf[..], &payload[consumed..]);
            // A short write is `Ok` with a residual, not an error: on a
            // non-blocking socket that is the ordinary backpressure outcome,
            // and the caller learns of it from `buf.is_empty()`.
            result.expect("a short write is not a failure");
        }

        assert_eq!(&*transport.written.borrow(), &payload);
    }

    /// A hard write error after partial progress reports the failure and
    /// leaves exactly the bytes the transport never accepted queued.
    #[test]
    fn hard_write_error_after_progress_keeps_the_unwritten_suffix() {
        let payload = (0_u8..17).collect::<Vec<_>>();
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&payload);
        let mut transport = ScriptedTransport::partial_writes(3);
        transport.fail_after_bytes = Some(6);

        try_flush_write_buf(&mut buf, &mut transport).expect("first short write");
        // The second flush accepts three more bytes, then the next write in
        // the same flush fails hard.
        let err = try_flush_write_buf(&mut buf, &mut transport)
            .expect_err("the second flush hits the hard error");

        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(&buf[..], &payload[6..]);
        assert_eq!(&*transport.written.borrow(), &payload[..6]);
    }

    /// A transport that accepts nothing and reports `Ok(0)` for a non-empty
    /// buffer: terminal non-progress, not backpressure.
    struct ZeroWriteTransport {
        fake_fd: FakeSocketFd,
    }

    impl io::Read for ZeroWriteTransport {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::WouldBlock))
        }
    }

    impl io::Write for ZeroWriteTransport {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Ok(0)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl BlockingTransport for ZeroWriteTransport {
        fn set_nonblocking(&mut self, _nonblocking: bool) -> io::Result<()> {
            Ok(())
        }

        fn shutdown_write(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn socket_fd(&self) -> std::os::unix::io::BorrowedFd<'_> {
            self.fake_fd.borrow()
        }
    }

    /// A transport that returns `Ok(0)` for a non-empty buffer reports
    /// terminal non-progress (`WriteZero`), not silent backpressure.
    ///
    /// Fail-when-reverted: the old `Ok(0) => break` folded zero progress into
    /// the `WouldBlock` disposition, so a wedged writer kept reporting `Ok`
    /// with a residual and no error ever surfaced.
    #[test]
    fn a_zero_byte_write_on_a_non_empty_buffer_is_terminal() {
        let payload = vec![1_u8, 2, 3];
        let mut buf = BytesMut::new();
        buf.extend_from_slice(&payload);
        let mut transport = ZeroWriteTransport {
            fake_fd: FakeSocketFd::new(),
        };

        let err = try_flush_write_buf(&mut buf, &mut transport)
            .expect_err("a zero-byte write on a non-empty buffer is terminal");
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);
        // Nothing was consumed from the buffer.
        assert_eq!(&buf[..], &payload[..]);
    }

    /// Once closure is published, `poll` does no transport I/O at all: the
    /// queued flush, a due tick, and a pending inbound tick are all left
    /// alone, and no event follows `Closed`.
    #[test]
    fn poll_after_closure_does_no_transport_io() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        let mut state = make_state(DFlags::default(), clock, t0);
        // An inbound tick frame is waiting on the transport.
        let mut transport = ScriptedTransport::with_read(vec![0, 0, 0, 0]);
        let wakeup = test_wakeup_pipe();
        state.write_buf.extend_from_slice(&[1, 2, 3]);
        state.mark_closed(crate::NodeDownReason::ConnectionClosed);
        // Past the tick interval, so a tick would be due on a live connection.
        FakeClock::advance(&shared, Duration::from_millis(60));

        use std::os::unix::io::AsFd;
        let first = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(10),
        )
        .expect("the first poll delivers the Closed event");
        assert!(
            matches!(first.as_slice(), [DistEvent::Closed { .. }]),
            "only Closed is delivered; got {first:?}"
        );
        let second = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(10),
        );
        assert!(
            matches!(second, Err(DriverError::Closed)),
            "the second poll reports the closed connection; got {second:?}"
        );

        assert_eq!(
            transport.read_queue.borrow().len(),
            1,
            "a closed connection must not read the transport"
        );
        assert_eq!(
            &*transport.written.borrow(),
            &Vec::<u8>::new(),
            "a closed connection must not write queued bytes or ticks"
        );
        assert_eq!(&state.write_buf[..], &[1, 2, 3]);
    }

    /// The latest whole-second offset from `base` that `Instant` can hold.
    fn latest_whole_second_instant(base: Instant) -> Instant {
        let (mut lo, mut hi) = (0_u64, u64::MAX / 2);
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if base.checked_add(Duration::from_secs(mid)).is_some() {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        base + Duration::from_secs(lo)
    }

    /// A clock at the edge of `Instant`'s range saturates the dead-peer
    /// deadline in the constructor and `set_net_ticktime`, and `poll` (with
    /// default tick settings) neither panics nor sends a spurious tick.
    #[test]
    fn extreme_clock_does_not_panic_the_constructor_or_poll() {
        let far = latest_whole_second_instant(Instant::now());
        let (clock, _shared) = FakeClock::new(far);
        let tick = TickConfig {
            clock_source: Some(Arc::new(clock)),
            ..Default::default()
        };
        let mut state = BlockingDistState::new(
            Connection::establish(DFlags::default(), 1, 7),
            PeerInfo {
                name: NodeName::parse("peer@127.0.0.1").expect("valid"),
                creation: 7,
            },
            DFlags::default(),
            tick,
            far,
            NodeName::parse("local@127.0.0.1").expect("valid"),
            1,
        );
        assert_eq!(
            state.not_responding_at, far,
            "the deadline falls back to now"
        );
        state
            .set_net_ticktime(Duration::MAX)
            .expect("the tick ratio is valid");

        let mut transport = ScriptedTransport::idle();
        let wakeup = test_wakeup_pipe();
        use std::os::unix::io::AsFd;
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("poll at the edge of the clock range");
        assert!(events.is_empty(), "got {events:?}");
        assert_eq!(&*transport.written.borrow(), &Vec::<u8>::new());
    }

    // -----------------------------------------------------------------------
    // Outbound watermark vs. the outbound atom cache
    //
    // Before the fix: both `send` and `send_blocking` called
    // `Connection::send` first and compared the post-append length against
    // `max_pending_writes_bytes` afterwards. `Connection::send` assigns atom-
    // cache slots as it encodes and has no rollback, so a refusal advanced
    // the outbound cache for a frame the peer never received -- every later
    // `ATOM_CACHE_REF` on the connection then resolved against a table the
    // peer does not have.
    //
    // After the fix: the watermark is decided before the codec is touched.
    // -----------------------------------------------------------------------

    /// A `RegSend` carrying `payload_len` filler bytes to `to_name`.
    ///
    /// `to_name` is the lever the atom-cache assertions pull: a name the
    /// connection has not sent before is a cache *miss*, so encoding it
    /// bumps `outbound_misses`, and also `outbound_entries` when the name's
    /// slot is empty (a colliding occupied slot counts a miss but installs
    /// nothing).
    fn watermark_reg_send(to_name: &str, payload_len: usize) -> DistMessage {
        DistMessage::RegSend {
            from: Pid::new(local(), 0, 0, 1),
            to_name: to_name.parse::<Atom>().expect("atom"),
            message: Term::Binary(vec![0u8; payload_len]),
            trace_token: None,
        }
    }

    fn outbound_cache_stats(state: &BlockingDistState) -> crate::AtomCacheStats {
        state
            .connection
            .as_ref()
            .expect("connection is live")
            .atom_cache_stats()
            .expect("DistHdrAtomCache negotiated, so the cache exists")
    }

    /// Offer `RegSend`s with distinct target atoms until one is refused.
    ///
    /// Returns the messages that were accepted, the message that was refused,
    /// and the outbound cache stats as of the last acceptance -- i.e. the
    /// state the refusal must leave untouched. Deliberately does not assume
    /// *which* offer gets refused, so the assertions hold for a post-append
    /// predicate as well as the pre-append one, and the test measures the
    /// cache rather than the arithmetic.
    fn fill_until_refused(
        state: &mut BlockingDistState,
        transport: &mut ScriptedTransport,
    ) -> (Vec<DistMessage>, DistMessage, crate::AtomCacheStats) {
        let mut accepted = Vec::new();
        let mut before = outbound_cache_stats(state);
        for n in 0..64 {
            let msg = watermark_reg_send(&format!("target_{n}"), 200);
            match send(state, transport, msg.clone()) {
                Ok(()) => {
                    accepted.push(msg);
                    before = outbound_cache_stats(state);
                }
                Err(DriverError::WriteBufferFull { .. }) => return (accepted, msg, before),
                Err(other) => panic!("expected WriteBufferFull, got: {other:?}"),
            }
        }
        panic!("the write buffer never crossed its watermark");
    }

    /// A send refused at the write watermark does not advance the outbound
    /// atom cache: the next frame encodes exactly as it would have if the
    /// refused send had never been attempted.
    ///
    /// Fail-when-reverted: with the cap enforced after `Connection::send`,
    /// the refused message still teaches its target atom to the cache, so
    /// `outbound_entries` / `outbound_misses` move and the re-sent frame
    /// carries an `ATOM_CACHE_REF` where the reference connection emits the
    /// atom in full -- both asserts fail.
    #[test]
    fn a_refused_send_leaves_the_outbound_atom_cache_untouched() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        assert!(
            flags.contains(DFlag::DistHdrAtomCache),
            "the default flag set must negotiate the atom cache for this test to mean anything"
        );
        let mut state = make_state(flags, clock, t0);
        state.tick.max_pending_writes_bytes = 512;
        // Nothing the driver writes is ever accepted, so queued bytes stay
        // queued and the buffer climbs to its watermark.
        let mut transport = ScriptedTransport::write_stalled();

        let (accepted, refused, before) = fill_until_refused(&mut state, &mut transport);

        assert_eq!(
            before,
            outbound_cache_stats(&state),
            "the refused frame must not have been encoded, so the cache cannot have moved"
        );

        // End-to-end: a reference connection fed only the accepted messages
        // must encode the refused one byte-identically to ours.
        let mut reference = Connection::establish(flags, 1, 7);
        for msg in accepted {
            reference
                .send(msg)
                .expect("reference encodes an accepted message");
        }
        let expected = reference
            .send(refused.clone())
            .expect("reference encodes the refused message");

        state.write_buf.clear();
        send(&mut state, &mut transport, refused).expect("send once the buffer has drained");
        assert_eq!(
            &state.write_buf[..],
            &expected[..],
            "our cache diverged from a connection that never saw the refused frame"
        );
    }

    /// `send_blocking` waits out a full write buffer and times out rather
    /// than returning `WriteBufferFull`, and it does not let the codec touch
    /// the outbound atom cache while it waits.
    ///
    /// Fail-when-reverted: encoding before the cap check bumps
    /// `outbound_entries` / `outbound_misses` for the target atom, so the
    /// stats comparison fails; refusing instead of waiting fails the
    /// `Timeout { stage: Write }` assertion.
    #[test]
    fn a_stalled_send_blocking_waits_without_touching_the_outbound_atom_cache() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        state.tick.max_pending_writes_bytes = 512;
        let mut transport = ScriptedTransport::write_stalled();
        let wakeup = test_wakeup_pipe();

        let _ = fill_until_refused(&mut state, &mut transport);
        let before = outbound_cache_stats(&state);

        let deadline = Instant::now() + Duration::from_millis(50);
        let err = send_blocking(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            watermark_reg_send("blocking_target", 200),
            deadline,
        )
        .expect_err("the transport never drains, so the deadline must fire");
        assert!(
            matches!(
                err,
                DriverError::Timeout {
                    stage: TimeoutStage::Write
                }
            ),
            "expected Timeout(Write), got: {err:?}"
        );

        assert_eq!(
            before,
            outbound_cache_stats(&state),
            "the message was never encoded, so the cache cannot have moved"
        );
    }

    // -----------------------------------------------------------------------
    // FAILING TEST -- Finding 1
    //
    // Before the fix: `last_read_at` is only bumped when `feed_bytes`
    // produces at least one event. With partial bytes (no complete frame),
    // `last_read_at` stays at its initial value, so the dead-peer deadline
    // fires prematurely.
    //
    // After the fix: any successful non-zero read must bump `last_read_at`,
    // independent of whether events were decoded.
    // -----------------------------------------------------------------------

    /// A peer dripping partial-frame bytes is not declared dead: `last_read_at`
    /// advances on any non-zero read, even when no complete dist frame decodes.
    ///
    /// Fail-when-reverted: if `last_read_at` is only bumped on events,
    /// `state.last_read_at == before` after feeding partial bytes, and the
    /// assert fails.
    #[test]
    fn partial_read_advances_last_read_at() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        // Test does not depend on visibility; the default flag set (hidden,
        // no `DFlag::Published`) is fine. The partial-read accounting path
        // is independent of the peer-visibility policy.
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        // The last_read_at is initialised to `now` at construction; record it.
        let before = state.last_read_at;

        // Advance the fake clock slightly so the clock reading is strictly
        // after construction; then deliver 3 bytes that do NOT form a
        // complete dist frame (a dist frame header is 4 bytes: 4-byte length
        // prefix then payload; 3 bytes cannot decode even the header).
        FakeClock::advance(&shared, Duration::from_millis(10));
        let partial_bytes = vec![0x00, 0x00, 0x10]; // 3 bytes, incomplete header

        let mut transport = ScriptedTransport::with_read(partial_bytes);
        let wakeup = test_wakeup_pipe();

        // Run one poll iteration with a short timeout. The scripted read
        // returns the 3 partial bytes, then times out (no more data).
        use std::os::unix::io::AsFd;
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(20),
        )
        .expect("a partial read is not a failure");
        assert!(events.is_empty(), "no complete frame decoded: {events:?}");

        // The dead-peer deadline restarts from the (fake) read time.
        assert_eq!(
            state.not_responding_at,
            t0 + Duration::from_millis(10) + Duration::from_millis(200)
        );

        // After receiving ANY bytes, `last_read_at` must have advanced past
        // the initial value -- even though no event was decoded.
        assert!(
            state.last_read_at > before,
            "partial bytes must advance last_read_at (dead-peer deadline pushed out); \
             last_read_at is still at before={before:?}"
        );
    }

    // -----------------------------------------------------------------------
    // FAILING TEST -- Finding 2
    //
    // Before the fix: ticks are only sent when
    //   `now >= last_write_at + tick_interval && write_buf.is_empty()`.
    // A hidden peer under sustained writes (write_buf non-empty) never gets
    // a tick, so the hidden peer declares erly dead.
    //
    // After the fix: when the peer is hidden (negotiated flags do NOT
    // contain DFlag::Published) AND nothing has been read this cycle
    // (`bytes_received` hasn't advanced since last tick check / last_read_at
    // is old), send a tick even when write_buf is non-empty.
    // -----------------------------------------------------------------------

    /// A hidden peer under sustained writes still queues ticks.
    ///
    /// Only queue admission is asserted here (the transport never accepts a
    /// byte, so nothing is delivered). The tick-send attempt may itself time out (the transport is
    /// write-stalled), in which case the tick bytes are queued into write_buf
    /// rather than sent immediately -- but crucially, the tick path IS entered
    /// for a hidden peer even when write_buf was already non-empty.  The test
    /// verifies this by checking that write_buf grew by 4 bytes (the queued
    /// tick frame `[0,0,0,0]`) after the poll.
    ///
    /// Fail-when-reverted: if the tick condition still requires
    /// `write_buf.is_empty()`, the hidden-peer branch is never reached and
    /// write_buf stays at its initial 3-byte length.
    #[test]
    fn hidden_peer_gets_tick_during_active_writes() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        // Hidden peer: flags WITHOUT DFlag::Published.
        let flags = DFlags::default().clear(DFlag::Published);
        let mut state = make_state(flags, clock, t0);

        // Put bytes in the write buffer to simulate active writes.
        state.write_buf.extend_from_slice(&[0x00, 0x01, 0x02]);
        let write_buf_before = state.write_buf.len(); // 3

        // Advance the clock past tick_interval (200ms / 4 = 50ms).
        FakeClock::advance(&shared, Duration::from_millis(60));

        // Transport: writes always report WouldBlock, so the flush stalls and
        // write_buf stays non-empty. The tick is appended into write_buf
        // behind the pending bytes, and the stalled flush leaves it queued.
        let mut transport = ScriptedTransport::idle();
        transport.write_would_block_all = true;
        let wakeup = test_wakeup_pipe();

        // Run a poll iteration (very short -- we just want the tick-send step).
        use std::os::unix::io::AsFd;
        let _ = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(10),
        );

        // For a hidden peer, the tick-send branch was entered: tick bytes
        // (4 zero bytes) were queued into write_buf when the direct write
        // timed out. write_buf must have grown by 4 from its initial size.
        let write_buf_after = state.write_buf.len();
        assert_eq!(
            write_buf_after,
            write_buf_before + 4,
            "hidden peer tick must queue 4 bytes into write_buf when direct write \
             stalls; before={write_buf_before}, after={write_buf_after}"
        );
        // The queued tick is the last 4 bytes and must be all-zero.
        let tail = &state.write_buf[write_buf_before..];
        assert_eq!(
            tail,
            &[0u8, 0, 0, 0],
            "queued tick frame must be 4 zero bytes; got: {tail:?}"
        );
    }

    /// A visible peer under sustained writes does NOT get a spurious tick.
    ///
    /// Confirms the hidden-peer special case is not applied to visible peers
    /// (the existing behavior for visible peers is preserved).
    #[test]
    fn visible_peer_no_tick_during_active_writes() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        // Visible peer: flags WITH DFlag::Published. The default flag set
        // does NOT include Published (per `DFlags::default`'s doc, OTP sets
        // it conditionally via `adjust_flags`/`publish_flag`); we must set
        // it explicitly to model the visible-peer policy here.
        let flags = DFlags::default().set(DFlag::Published);
        let mut state = make_state(flags, clock, t0);

        // Put bytes in write_buf and stall the socket so the flush cannot drain.
        state.write_buf.extend_from_slice(&[0x00, 0x01, 0x02]);
        let write_buf_before = state.write_buf.len(); // 3

        // Advance past tick interval.
        FakeClock::advance(&shared, Duration::from_millis(60));

        let mut transport = ScriptedTransport::idle();
        transport.write_would_block_all = true;
        let wakeup = test_wakeup_pipe();

        use std::os::unix::io::AsFd;
        // The poll whose buffer effect is asserted must itself be checked: an
        // early error (a dead peer, a transport failure) would also leave
        // `write_buf` untouched, so only a clean `Ok` batch with no events
        // proves the tick step was evaluated on a live connection.
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(10),
        )
        .expect("the poll must not fail: the peer is alive and writes are merely stalled");
        assert!(
            events.is_empty(),
            "no events are expected during an active write; got {events:?}"
        );

        // For a visible peer, the hidden-peer special case must NOT fire:
        // write_buf must not have grown by a tick frame.
        let write_buf_after = state.write_buf.len();
        assert_eq!(
            write_buf_after, write_buf_before,
            "visible peer must NOT get a tick queued when write_buf is non-empty; \
             before={write_buf_before}, after={write_buf_after}"
        );
    }

    // -----------------------------------------------------------------------
    // FAILING TEST -- Finding 3
    //
    // Before the fix: `send_blocking` discards `poll`'s result with `let _ =`.
    // When `poll` returns `PeerNotResponding` the loop spins until its own
    // deadline fires and returns `Timeout { stage: Write }`.
    //
    // After the fix: `send_blocking` captures `poll`'s result; if it indicates
    // the peer is down, that error is propagated immediately.
    // -----------------------------------------------------------------------

    /// `send_blocking` to a peer that goes not-responding mid-send surfaces
    /// `PeerNotResponding`, not `Timeout { stage: Write }`.
    ///
    /// Fail-when-reverted: the old `let _ = poll(...)` drops the error and
    /// the loop returns `Timeout(Write)` instead.
    #[test]
    fn send_blocking_propagates_peer_not_responding() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        // Make the peer appear dead: advance the clock past net_ticktime
        // (200ms). The next `poll` call inside `send_blocking` will hit
        // the dead-peer detection branch and emit PeerNotResponding.
        FakeClock::advance(&shared, Duration::from_millis(250));

        // Transport: write always times out so the flush in send_blocking
        // stalls and we enter the poll branch.
        let mut transport = ScriptedTransport::idle();
        transport.write_would_block_all = true;
        let wakeup = test_wakeup_pipe();

        // Build a minimal message.
        let from_pid = Pid::new(local(), 0, 0, 1);
        let msg = DistMessage::RegSend {
            from: from_pid,
            to_name: "rex".parse::<Atom>().expect("atom"),
            message: Term::Nil,
            trace_token: None,
        };

        // Use a generous deadline so the test would definitely timeout
        // via write-deadline if the fix is absent, not via the send_blocking
        // deadline.
        let deadline = Instant::now() + Duration::from_secs(5);
        use std::os::unix::io::AsFd;
        let result = send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), msg, deadline);

        // Must propagate PeerNotResponding (or the Closed variant that
        // wraps it), NOT Timeout { stage: Write }.
        match &result {
            Err(crate::blocking::driver::DriverError::PeerNotResponding) => {
                // Expected.
            }
            Err(crate::blocking::driver::DriverError::Closed) => {
                // Also acceptable: the first poll call emits Closed +
                // PeerNotResponding; subsequent calls return Closed.
            }
            other => {
                panic!("expected PeerNotResponding or Closed from send_blocking, got: {other:?}")
            }
        }

        // The reason-bearing lifecycle cause must be queued too: dead-peer
        // detection pushes PeerNotResponding before the close is signalled.
        let lifecycle = state.drain_lifecycle_events();
        assert!(
            lifecycle.iter().any(|e| matches!(
                e,
                crate::blocking::events::DistConnectionEvent::PeerNotResponding
            )),
            "a dead-peer send must record PeerNotResponding in the lifecycle \
             queue; got: {lifecycle:?}"
        );
    }

    /// A transport that drains writes one byte at a time (forcing
    /// `send_blocking` into its partial-flush poll branch) and serves a single
    /// scripted inbound read before timing out.
    struct DripTransport {
        read_queue: RefCell<VecDeque<Vec<u8>>>,
        /// Toggles each `write` call: accept one byte, then report `WouldBlock`
        /// so `try_flush_write_buf` returns with the buffer still non-empty and
        /// `send_blocking`'s flush loop is forced into its poll branch.
        write_stall: Cell<bool>,
        /// Pre-signaled socket so the readiness wait immediately sees it as ready.
        fake_fd: FakeSocketFd,
    }

    impl DripTransport {
        fn new(inbound: Vec<u8>) -> Self {
            let mut q = VecDeque::new();
            q.push_back(inbound);
            Self {
                read_queue: RefCell::new(q),
                write_stall: Cell::new(false),
                fake_fd: FakeSocketFd::new(),
            }
        }
    }

    impl io::Read for DripTransport {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.read_queue.borrow_mut().pop_front() {
                Some(bytes) => {
                    let n = bytes.len().min(buf.len());
                    buf[..n].copy_from_slice(&bytes[..n]);
                    Ok(n)
                }
                // See `ScriptedTransport::read`: nothing available on a
                // non-blocking socket is `WouldBlock`, not `TimedOut`.
                None => Err(io::Error::from(io::ErrorKind::WouldBlock)),
            }
        }
    }

    impl io::Write for DripTransport {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            // Accept one byte, then stall on the next call so the buffer
            // drains across many flush-loop iterations, each separated by a
            // poll (where the scripted inbound read is delivered). The stall
            // is `WouldBlock` (the ordinary non-blocking backpressure
            // outcome), not `Ok(0)`, which the flush treats as terminal.
            if self.write_stall.get() {
                self.write_stall.set(false);
                Err(io::Error::from(io::ErrorKind::WouldBlock))
            } else {
                self.write_stall.set(true);
                Ok(1)
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl BlockingTransport for DripTransport {
        fn set_nonblocking(&mut self, _nonblocking: bool) -> io::Result<()> {
            Ok(())
        }
        fn shutdown_write(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn socket_fd(&self) -> std::os::unix::io::BorrowedFd<'_> {
            self.fake_fd.borrow()
        }
    }

    /// Encode a `RegSend` from a peer-side `Connection` into the wire bytes our
    /// `state.connection` will decode into a `DistEvent::Message`.
    fn inbound_regsend_frame(flags: DFlags) -> Vec<u8> {
        let mut peer = Connection::establish(flags, 7, 1);
        let msg = DistMessage::RegSend {
            from: Pid::new("peer@127.0.0.1".parse::<Atom>().expect("atom"), 0, 0, 7),
            to_name: "rex".parse::<Atom>().expect("atom"),
            message: Term::Atom("ping".parse().expect("atom")),
            trace_token: None,
        };
        peer.send(msg).expect("peer encodes RegSend")
    }

    // -----------------------------------------------------------------------
    // REGRESSION TEST: events observed while send_blocking flushes must be
    // re-queued, not dropped.
    //
    // Before the fix: `send_blocking`'s flush loop discards the events
    // returned by its internal `poll` (`Ok(_events) => {}`). An inbound
    // `DistEvent::Message` arriving during the blocking write is silently
    // lost -- the caller's next `poll()` never sees it.
    //
    // After the fix: those events are re-queued onto `state.event_queue`, so
    // the next `poll()` returns the inbound message.
    // -----------------------------------------------------------------------

    /// An inbound message arriving during `send_blocking` is observable on the
    /// next `poll`.
    ///
    /// Fail-when-reverted: with the events dropped, the post-send `poll`
    /// returns no `DistEvent::Message` and the assert fails.
    #[test]
    fn send_blocking_requeues_inbound_message_for_next_poll() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        // Keep the dead-peer deadline far away; the inbound read also bumps
        // last_read_at during the poll.
        let _ = &shared;

        let inbound = inbound_regsend_frame(flags);
        let mut transport = DripTransport::new(inbound);
        let wakeup = test_wakeup_pipe();

        let out = DistMessage::RegSend {
            from: Pid::new(local(), 0, 0, 1),
            to_name: "rex".parse::<Atom>().expect("atom"),
            message: Term::Nil,
            trace_token: None,
        };

        // Generous deadline so the slow one-byte-per-write drain completes.
        let deadline = Instant::now() + Duration::from_secs(5);
        use std::os::unix::io::AsFd;
        send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), out, deadline)
            .expect("send_blocking drains and returns Ok");

        // The inbound message must survive: it was read during a flush-loop
        // poll and re-queued. The next poll returns it -- and it must be
        // byte-identical to the inbound RegSend, not just any message event.
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(10),
        )
        .expect("poll after send_blocking");
        let [DistEvent::Message(m)] = &events[..] else {
            panic!("expected exactly the re-queued message event; got events: {events:?}")
        };
        assert_eq!(
            m.as_ref(),
            &DistMessage::RegSend {
                from: Pid::new("peer@127.0.0.1".parse::<Atom>().expect("atom"), 0, 0, 7),
                to_name: "rex".parse::<Atom>().expect("atom"),
                message: Term::Atom("ping".parse::<Atom>().expect("atom")),
                trace_token: None,
            },
            "the re-queued message must be the exact inbound RegSend; got {:?}",
            m.as_ref()
        );
    }

    /// A zero-timeout poll performs one non-blocking transport read, not
    /// only a decoded-event drain.
    ///
    /// The blocking RPC deadline finalizer calls `poll(Duration::ZERO)` for
    /// a final receive of bytes already in the OS receive buffer (gen.erl
    /// `do_call`'s same-receive reply arm). Before the fix the zero path
    /// returned `Ok(vec![])` before the readiness/read dispatch, so a reply
    /// that landed in the kernel buffer but had not been handed to the
    /// decoder was invisible to the caller about to report Timeout.
    ///
    /// Fail-when-reverted: the pre-fix zero path never reaches the
    /// transport's `read`, so the scripted frame is never consumed and the
    /// event list comes back empty.
    #[test]
    fn zero_timeout_poll_performs_one_nonblocking_read() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        let inbound = inbound_regsend_frame(flags);
        let mut transport = ScriptedTransport::with_read(inbound);
        let wakeup = test_wakeup_pipe();

        use std::os::unix::io::AsFd;
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::ZERO,
        )
        .expect("poll(ZERO) succeeds");
        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Message(_))),
            "poll(ZERO) must attempt one non-blocking read of bytes already in \
             the transport; got events: {events:?}"
        );
    }

    // -----------------------------------------------------------------------
    // REGRESSION TEST: close() must publish the Closed lifecycle event so
    // post-close polls observe the shutdown instead of a bare Err(Closed).
    //
    // Before the fix: `close()` discards the state machine but never sets
    // `closed_signaled` or emits `DistEvent::Closed`. A caller polling
    // after `close()` gets a bare `Err(Closed)` with no lifecycle event.
    //
    // After the fix: `close()` emits the lifecycle `Closed` transition, so the
    // next `poll()` returns `DistEvent::Closed`.
    // -----------------------------------------------------------------------

    /// `poll` after `close` yields the `Closed` lifecycle event.
    ///
    /// Driver-level lifecycle witness: this drives the raw `close` and `poll`
    /// functions over retained `BlockingDistState`; facade-level connection
    /// ownership is covered by the connection tests.
    ///
    /// Fail-when-reverted: without the lifecycle emit in `close`, the post-close
    /// poll returns `Err(Closed)` and never a `DistEvent::Closed`.
    #[test]
    fn poll_after_close_yields_closed_lifecycle_event() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        let mut transport = ScriptedTransport::idle();
        let wakeup = test_wakeup_pipe();
        close(&mut state, &mut transport).expect("close succeeds");

        // The lifecycle close event must have been emitted.
        use std::os::unix::io::AsFd;
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(10),
        )
        .expect("poll after close");
        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Closed { .. })),
            "poll after close must return DistEvent::Closed; got events: {events:?}"
        );

        // The lifecycle stream must also carry the Closed transition.
        let lifecycle = state.drain_lifecycle_events();
        assert!(
            lifecycle
                .iter()
                .any(|e| matches!(e, crate::blocking::events::DistConnectionEvent::Closed)),
            "close must push a lifecycle Closed event; got: {lifecycle:?}"
        );
    }

    fn a_ref(id: u32) -> Ref {
        Ref::new(local(), 1, &[id, 0, 0x8000_0000]).expect("valid ref")
    }

    fn a_pid(id: u32) -> Pid {
        Pid::new(local(), id, 0, 1)
    }

    /// Build the canonical `{[alias|Mref], Reply}` gen:reply payload OTP sends
    /// to an alias (gen.erl:549-550 `Alias ! {Tag, Reply}`).
    fn alias_reply_payload(alias: &Ref, alias_atom: &Atom, reply: Term) -> Term {
        let tag = Term::List {
            elements: vec![Term::Atom(alias_atom.clone())],
            tail: Box::new(Term::Reference(alias.clone())),
        };
        Term::Tuple(vec![tag, reply])
    }

    /// A `{badrpc, Reason}` reply Reason term.
    fn badrpc(reason: &str) -> Term {
        Term::Tuple(vec![
            Term::Atom("badrpc".parse().unwrap()),
            Term::Atom(reason.parse().unwrap()),
        ])
    }

    #[test]
    fn reply_matcher_accepts_alias_send_to_our_alias() {
        let alias = a_ref(1);
        let me = a_pid(1);
        let alias_atom: Atom = "alias".parse().unwrap();
        let node = Term::Atom("peer@host".parse().unwrap());
        let reply = DistMessage::AliasSend {
            from: a_pid(99),
            alias: alias.clone(),
            message: alias_reply_payload(&alias, &alias_atom, node.clone()),
            trace_token: None,
        };
        assert_eq!(
            health_reply_term(&reply, &alias, &me, &alias_atom),
            Some(&node)
        );
    }

    #[test]
    fn reply_matcher_accepts_altact_alias_send_to_our_alias() {
        use crate::AltactTarget;
        // Modern OTP-28+ peer: the alias reply arrives as ALTACT_SIG_SEND.
        let alias = a_ref(1);
        let me = a_pid(1);
        let alias_atom: Atom = "alias".parse().unwrap();
        let node = Term::Atom("peer@host".parse().unwrap());
        let reply = DistMessage::AltactSigSend {
            from: a_pid(99),
            to: AltactTarget::Alias(alias.clone()),
            is_exit: false,
            prio: false,
            payload: alias_reply_payload(&alias, &alias_atom, node.clone()),
            trace_token: None,
        };
        assert_eq!(
            health_reply_term(&reply, &alias, &me, &alias_atom),
            Some(&node)
        );
    }

    #[test]
    fn reply_matcher_rejects_badrpc_addressed_to_our_alias() {
        // A crashed rex worker replies `{badrpc, Reason}` to *our* alias. The
        // round trip completed, but it is not a clean `erlang:node/0` result;
        // health_check must treat it as a mismatch, not success. The matcher
        // returns the body and the caller runs is_badrpc on it.
        let alias = a_ref(1);
        let me = a_pid(1);
        let alias_atom: Atom = "alias".parse().unwrap();
        let body = badrpc("nodedown");
        let reply = DistMessage::AliasSend {
            from: a_pid(99),
            alias: alias.clone(),
            message: alias_reply_payload(&alias, &alias_atom, body.clone()),
            trace_token: None,
        };
        let got = health_reply_term(&reply, &alias, &me, &alias_atom);
        assert_eq!(got, Some(&body));
        assert!(
            crate::rpc::is_badrpc(got.unwrap()).is_some(),
            "the matched body must be recognised as a badrpc envelope"
        );
    }

    #[test]
    fn reply_matcher_ignores_altact_exit_to_our_alias() {
        use crate::AltactTarget;
        // An ALTACT exit signal (is_exit=true) is not a call reply.
        let alias = a_ref(1);
        let me = a_pid(1);
        let alias_atom: Atom = "alias".parse().unwrap();
        let exit = DistMessage::AltactSigSend {
            from: a_pid(99),
            to: AltactTarget::Alias(alias.clone()),
            is_exit: true,
            prio: false,
            payload: Term::Atom("killed".parse().unwrap()),
            trace_token: None,
        };
        assert_eq!(health_reply_term(&exit, &alias, &me, &alias_atom), None);
    }

    #[test]
    fn reply_matcher_ignores_alias_send_to_a_different_alias() {
        let alias = a_ref(1);
        let me = a_pid(1);
        let alias_atom: Atom = "alias".parse().unwrap();
        // Same shape, different alias -- not our probe's reply.
        let other_alias = a_ref(2);
        let other = DistMessage::AliasSend {
            from: a_pid(99),
            alias: other_alias.clone(),
            message: alias_reply_payload(
                &other_alias,
                &alias_atom,
                Term::Atom("peer@host".parse().unwrap()),
            ),
            trace_token: None,
        };
        assert_eq!(health_reply_term(&other, &alias, &me, &alias_atom), None);
    }

    #[test]
    fn reply_matcher_ignores_unrelated_messages() {
        let alias = a_ref(1);
        let me = a_pid(1);
        let alias_atom: Atom = "alias".parse().unwrap();
        // A RegSend (e.g. unrelated traffic) is not the probe's reply: the
        // probe must ignore it and keep waiting, not treat it as success.
        let unrelated = DistMessage::RegSend {
            from: a_pid(99),
            to_name: "some_server".parse().unwrap(),
            message: Term::Atom("noise".parse().unwrap()),
            trace_token: None,
        };
        assert_eq!(
            health_reply_term(&unrelated, &alias, &me, &alias_atom),
            None
        );
        // A Send addressed to a *different* pid is also not ours.
        let to_other = DistMessage::Send {
            to: a_pid(2),
            message: Term::Atom("noise".parse().unwrap()),
            trace_token: None,
        };
        assert_eq!(health_reply_term(&to_other, &alias, &me, &alias_atom), None);
    }

    #[test]
    fn reply_matcher_accepts_legacy_send_and_send_sender() {
        let alias = a_ref(1);
        let me = a_pid(1);
        let alias_atom: Atom = "alias".parse().unwrap();
        let node = Term::Atom("peer@host".parse().unwrap());
        // Legacy pre-alias reply: `{[alias|Mref], Reply}` to our pid.
        let payload = alias_reply_payload(&alias, &alias_atom, node.clone());
        let legacy_send = DistMessage::Send {
            to: me.clone(),
            message: payload.clone(),
            trace_token: None,
        };
        assert_eq!(
            health_reply_term(&legacy_send, &alias, &me, &alias_atom),
            Some(&node)
        );
        let legacy_send_sender = DistMessage::SendSender {
            from: a_pid(99),
            to: me.clone(),
            message: payload,
            trace_token: None,
        };
        assert_eq!(
            health_reply_term(&legacy_send_sender, &alias, &me, &alias_atom),
            Some(&node)
        );
    }

    #[test]
    fn distinct_connections_get_distinct_probe_pids() {
        // Two connections (distinct incarnation slices) must not synthesise
        // the same from-pid -- the fixed `<node.0.0>` shortcut this replaced
        // gave every probe an identical identity.
        let (pid0, _) = probe_identity(&local(), 1, 0, 1);
        let (pid1, _) = probe_identity(&local(), 1, 1, 1);
        assert_ne!(
            pid0, pid1,
            "distinct instances must yield distinct from-pids"
        );
    }

    #[test]
    fn distinct_connections_get_distinct_probe_refs() {
        // Even at the same per-call counter, the incarnation slice keeps the
        // tag reference unique across connections.
        let (_, ref0) = probe_identity(&local(), 1, 0, 1);
        let (_, ref1) = probe_identity(&local(), 1, 1, 1);
        assert_ne!(
            ref0, ref1,
            "distinct instances must yield distinct tag references"
        );
    }

    // -----------------------------------------------------------------------
    // PeerNotResponding lifecycle event emitted before Closed
    //
    // Pre-fix: dead-peer detection called signal_closed_or_err directly,
    // which pushed only Closed. Callers could not distinguish "peer went
    // silent" from a clean TCP close via the lifecycle stream.
    //
    // Post-fix: PeerNotResponding is pushed to the lifecycle queue immediately
    // before signal_closed_or_err, so callers see both events in order.
    // -----------------------------------------------------------------------

    /// When the dead-peer deadline fires, the lifecycle queue contains
    /// `PeerNotResponding` immediately followed by `Closed`.
    ///
    /// Fail-when-reverted: without the `push_lifecycle(PeerNotResponding)`
    /// line, only `Closed` appears and the assertion fails.
    #[test]
    fn peer_not_responding_lifecycle_event_precedes_closed() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        let mut transport = ScriptedTransport::idle();
        let wakeup = test_wakeup_pipe();

        // Advance the fake clock past net_ticktime (200ms) so the dead-peer
        // check fires on the next poll iteration.
        FakeClock::advance(&shared, Duration::from_millis(250));

        // poll returns Ok (Closed event in the vec), not Err, on first fire.
        use std::os::unix::io::AsFd;
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(10),
        )
        .expect("first poll should return Ok with Closed event");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, crate::DistEvent::Closed { .. })),
            "expected DistEvent::Closed in poll result after dead-peer timeout; got: {events:?}"
        );

        // The lifecycle queue must contain PeerNotResponding before Closed.
        let lifecycle: Vec<_> = state.drain_lifecycle_events();
        let peer_not_responding_pos = lifecycle.iter().position(|e| {
            matches!(
                e,
                crate::blocking::events::DistConnectionEvent::PeerNotResponding
            )
        });
        let closed_pos = lifecycle
            .iter()
            .position(|e| matches!(e, crate::blocking::events::DistConnectionEvent::Closed));

        assert!(
            peer_not_responding_pos.is_some(),
            "PeerNotResponding must be in lifecycle queue after dead-peer timeout; \
             got: {lifecycle:?}"
        );
        assert!(
            closed_pos.is_some(),
            "Closed must be in lifecycle queue after dead-peer timeout; \
             got: {lifecycle:?}"
        );
        assert!(
            peer_not_responding_pos.unwrap() + 1 == closed_pos.unwrap(),
            "Closed must immediately follow PeerNotResponding in the lifecycle \
             queue; PeerNotResponding at {}, Closed at {}",
            peer_not_responding_pos.unwrap(),
            closed_pos.unwrap()
        );
    }

    // -----------------------------------------------------------------------
    // Live net-ticktime changes (`BlockingDistState::set_net_ticktime`)
    // -----------------------------------------------------------------------

    /// A ticktime change is honoured by the very next poll iteration: a gap
    /// that was inside the old tick interval produces a tick once the interval
    /// shortens.
    ///
    /// The interval used to be stamped at connect time and immutable for the
    /// life of the connection, so OTP's `net_kernel:set_net_ticktime/2` could
    /// not be implemented on top of it at all. The injected [`FakeClock`]
    /// carries all the cadence timing -- tick intervals and the
    /// not-responding deadline -- so those never race a wall clock; the
    /// poll's own wait bound is still a wall-clock timeout. The same 20 ms of
    /// (fake) silence is asserted twice, once per interval.
    ///
    /// Fail-when-reverted: leave `TickConfig::net_ticktime` untouched in
    /// `set_net_ticktime` and the second poll sends no tick.
    #[test]
    fn set_net_ticktime_moves_the_poll_loop_onto_the_new_cadence() {
        use std::os::unix::io::AsFd;

        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        let flags = DFlags::default().set(DFlag::Published);
        let mut state = make_state(flags, clock, t0);
        assert_eq!(
            state.tick_interval(),
            Duration::from_millis(50),
            "precondition: 200 ms / intensity 4"
        );

        // 20 ms of silence: inside the 50 ms interval, past a 15 ms one.
        FakeClock::advance(&shared, Duration::from_millis(20));

        let mut transport = ScriptedTransport::idle();
        let wakeup = test_wakeup_pipe();
        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("a quiet peer inside its deadline is not an error");
        assert_eq!(
            state.ticks_sent, 0,
            "20 ms is not yet a tick at the 50 ms interval"
        );

        state
            .set_net_ticktime(Duration::from_millis(60))
            .expect("60 ms / 4 = a 15 ms interval, over the 1 ms floor");
        assert_eq!(state.tick_interval(), Duration::from_millis(15));
        assert_eq!(state.net_ticktime(), Duration::from_millis(60));

        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("still inside the rescaled deadline");
        assert_eq!(
            state.ticks_sent, 1,
            "the same 20 ms gap must be an overdue tick once the interval is 15 ms: the poll \
             loop's tick decision has to read the NEW cadence, not the one stamped at connect"
        );
        assert_eq!(
            &*transport.written.borrow(),
            &[0u8, 0, 0, 0],
            "the tick that reached the wire must be the 4-zero-byte tick frame"
        );
    }

    /// Shortening the ticktime rescales the outstanding not-responding
    /// deadline instead of recomputing it, so a healthy-but-quiet connection
    /// is never declared dead on the spot.
    ///
    /// OTP counts consecutive missed ticks in the connection process
    /// (`dist_util:send_tick/2`'s `#tick{tick, ticked}`) and a ticktime change
    /// never touches that count -- `net_kernel` messages only the ticker
    /// process. A peer that has missed half its ticks still gets the other
    /// half, at the new period. Preserving the consumed *fraction* is the
    /// continuous analogue of that.
    ///
    /// Fail-when-reverted: recompute the deadline as
    /// `last_read_at + net_ticktime` and the first poll returns a
    /// `NetTickTimeout` close instead of nothing -- at the fake clock's 100 ms
    /// mark, `last_read_at + 80 ms` is already 20 ms in the past.
    #[test]
    fn shortening_the_ticktime_rescales_the_deadline_instead_of_killing_the_peer() {
        use std::os::unix::io::AsFd;

        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        let flags = DFlags::default().set(DFlag::Published);
        let mut state = make_state(flags, clock, t0);

        // Half of the 200 ms deadline consumed.
        FakeClock::advance(&shared, Duration::from_millis(100));

        state
            .set_net_ticktime(Duration::from_millis(80))
            .expect("80 ms / 4 = a 20 ms interval");
        assert_eq!(
            state.not_responding_at,
            t0 + Duration::from_millis(140),
            "half the 200 ms deadline was consumed, so half of the new 80 ms ticktime -- \
             40 ms -- must remain from the clock's 100 ms mark"
        );

        let mut transport = ScriptedTransport::idle();
        let wakeup = test_wakeup_pipe();
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("a live connection must not error");
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, crate::DistEvent::Closed { .. })),
            "the rescaled deadline has 40 ms left; shortening the ticktime must not declare a \
             healthy connection dead, which OTP's tick counter cannot do either; got {events:?}"
        );

        // Past the rescaled deadline it does fire, on the new schedule.
        FakeClock::advance(&shared, Duration::from_millis(41));
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("first fire returns Ok with a Closed event");
        assert!(
            events.iter().any(|e| matches!(
                e,
                crate::DistEvent::Closed {
                    reason: crate::NodeDownReason::NetTickTimeout
                }
            )),
            "past the rescaled deadline the peer must be declared not responding; got {events:?}"
        );
    }

    /// A ticktime that would drive the interval under 1 ms is refused and
    /// leaves every field untouched.
    ///
    /// OTP applies the same floor from the other direction: a requested
    /// ticktime below the intensity is clamped to `{I, 1}` -- "Max 1 tick per
    /// millisecond implies that minimum net tick time equals intensity"
    /// (`net_kernel.erl`, `handle_call({new_ticktime,T,TP}, ...)`). Erly
    /// refuses rather than clamps so the caller implementing
    /// `set_net_ticktime/2` learns its request was not honoured.
    #[test]
    fn set_net_ticktime_rejects_a_sub_millisecond_interval_and_changes_nothing() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let mut state = make_state(DFlags::default().set(DFlag::Published), clock, t0);
        let ticktime = state.net_ticktime();
        let interval = state.tick_interval();
        let deadline = state.not_responding_at;

        let err = state
            .set_net_ticktime(Duration::from_millis(3))
            .expect_err("3 ms over intensity 4 is 750 us per tick");
        assert!(
            matches!(
                err,
                crate::blocking::DistBlockingError::InvalidTickConfig { .. }
            ),
            "expected InvalidTickConfig, got {err:?}"
        );
        assert_eq!(state.net_ticktime(), ticktime, "ticktime must be untouched");
        assert_eq!(
            state.tick_interval(),
            interval,
            "interval must be untouched"
        );
        assert_eq!(
            state.not_responding_at, deadline,
            "the deadline must not be rescaled by a refused change"
        );
    }

    #[test]
    fn successive_probes_on_one_connection_get_distinct_refs() {
        // Within a connection the per-call counter keeps each probe's tag
        // reference unique; the from-pid is stable (one process identity).
        let (pid_a, ref_a) = probe_identity(&local(), 1, 7, 1);
        let (pid_b, ref_b) = probe_identity(&local(), 1, 7, 2);
        assert_eq!(pid_a, pid_b, "same connection keeps one from-pid");
        assert_ne!(ref_a, ref_b, "successive probes get distinct references");
    }

    // -----------------------------------------------------------------------
    // PeerClosed lifecycle event emitted before Closed on peer TCP FIN
    //
    // Pre-fix: the Ok(0) read branch called signal_closed_or_err directly,
    // which pushed only Closed. Callers could not distinguish "peer sent TCP
    // FIN" from a dead-peer timeout in the lifecycle stream.
    //
    // Post-fix: PeerClosed { reason: ConnectionClosed } is pushed to the
    // lifecycle queue immediately before signal_closed_or_err, so callers
    // see PeerClosed then Closed.
    // -----------------------------------------------------------------------

    /// When the transport returns Ok(0) (peer TCP FIN), the lifecycle queue
    /// contains `PeerClosed { reason: ConnectionClosed }` before `Closed`.
    ///
    /// Fail-when-reverted: without the push_lifecycle(PeerClosed) line,
    /// only `Closed` appears and the assertion fails.
    #[test]
    fn peer_eof_lifecycle_event_includes_peer_closed_before_closed() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        // Transport: immediately return Ok(0) on the first read (peer TCP FIN).
        let mut read_queue: std::collections::VecDeque<io::Result<Vec<u8>>> =
            std::collections::VecDeque::new();
        read_queue.push_back(Ok(Vec::new())); // Ok(0) == TCP FIN

        struct EofTransport {
            queue: std::cell::RefCell<std::collections::VecDeque<io::Result<Vec<u8>>>>,
            fake_fd: FakeSocketFd,
        }

        impl io::Read for EofTransport {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                match self.queue.borrow_mut().pop_front() {
                    Some(Ok(bytes)) => {
                        let n = bytes.len().min(buf.len());
                        buf[..n].copy_from_slice(&bytes[..n]);
                        Ok(n)
                    }
                    Some(Err(e)) => Err(e),
                    None => Err(io::Error::from(io::ErrorKind::WouldBlock)),
                }
            }
        }

        impl io::Write for EofTransport {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl crate::blocking::transport::BlockingTransport for EofTransport {
            fn set_nonblocking(&mut self, _nonblocking: bool) -> io::Result<()> {
                Ok(())
            }
            fn shutdown_write(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn socket_fd(&self) -> std::os::unix::io::BorrowedFd<'_> {
                self.fake_fd.borrow()
            }
        }

        let mut transport = EofTransport {
            queue: std::cell::RefCell::new(read_queue),
            fake_fd: FakeSocketFd::new(),
        };

        // poll returns Ok (Closed event in the vec) on first peer-EOF.
        let wakeup = test_wakeup_pipe();
        use std::os::unix::io::AsFd;
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(100),
        )
        .expect("peer-EOF poll should return Ok with Closed event");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, crate::DistEvent::Closed { .. })),
            "expected DistEvent::Closed in poll result after peer EOF; got: {events:?}"
        );

        // The lifecycle queue must contain PeerClosed(ConnectionClosed)
        // before Closed. (HandshakeBegin and HandshakeComplete are
        // pre-seeded; skip them.)
        let lifecycle: Vec<_> = state.drain_lifecycle_events();
        let peer_closed_pos = lifecycle.iter().position(|e| {
            matches!(
                e,
                crate::blocking::events::DistConnectionEvent::PeerClosed {
                    reason: crate::NodeDownReason::ConnectionClosed
                }
            )
        });
        let closed_pos = lifecycle
            .iter()
            .position(|e| matches!(e, crate::blocking::events::DistConnectionEvent::Closed));

        assert!(
            peer_closed_pos.is_some(),
            "PeerClosed must be in lifecycle queue after peer TCP FIN; got: {lifecycle:?}"
        );
        assert!(
            closed_pos.is_some(),
            "Closed must be in lifecycle queue after peer TCP FIN; got: {lifecycle:?}"
        );
        assert!(
            peer_closed_pos.unwrap() < closed_pos.unwrap(),
            "PeerClosed must precede Closed in lifecycle queue; \
             PeerClosed at {}, Closed at {}",
            peer_closed_pos.unwrap(),
            closed_pos.unwrap()
        );
    }

    // -----------------------------------------------------------------------
    // Non-blocking socket: `WouldBlock` and `TimedOut` are not the same error
    //
    // The driver used to keep the socket blocking and fake non-blocking I/O
    // with a 1 ms `SO_RCVTIMEO` before each read and a 1 ns `SO_SNDTIMEO`
    // around each flush. Under that shape `is_timeout_error` -- which folds
    // `WouldBlock` and `TimedOut` together -- was the right classifier, and
    // every retry arm used it. The socket is now non-blocking for the whole
    // post-handshake life of the connection, where the two errors mean
    // opposite things:
    //
    //   WouldBlock  EAGAIN, nothing available yet    -> retry
    //   TimedOut    ETIMEDOUT, the kernel gave up on
    //               retransmitting; the peer is gone -> close
    //
    // These tests pin both halves.
    // -----------------------------------------------------------------------

    /// A read that fails with `TimedOut` is a real `ETIMEDOUT` and must close
    /// the connection.
    ///
    /// Fail-when-reverted: restore the `Err(e) if is_timeout_error(&e)` retry
    /// arm on the post-wait read and this returns `Ok([])` instead -- the
    /// dead connection then lingers until the net-tick deadline notices, with
    /// the typed cause discarded.
    #[test]
    fn read_etimedout_closes_the_connection() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let mut state = make_state(DFlags::default(), clock, t0);

        let mut q: VecDeque<io::Result<Vec<u8>>> = VecDeque::new();
        q.push_back(Err(io::Error::from(io::ErrorKind::TimedOut)));
        let mut transport = ScriptedTransport {
            read_queue: RefCell::new(q),
            ..ScriptedTransport::idle()
        };

        let wakeup = test_wakeup_pipe();
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(50),
        )
        .expect("the close is reported as an event batch, not an Err");

        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Closed { .. })),
            "ETIMEDOUT must close the connection; got: {events:?}"
        );
    }

    /// A read that fails with `WouldBlock` is a spurious readiness wake and
    /// must be retried, not treated as a closed connection.
    #[test]
    fn read_wouldblock_is_retried_not_a_close() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let mut state = make_state(DFlags::default(), clock, t0);

        let mut q: VecDeque<io::Result<Vec<u8>>> = VecDeque::new();
        q.push_back(Err(io::Error::from(io::ErrorKind::WouldBlock)));
        let mut transport = ScriptedTransport {
            read_queue: RefCell::new(q),
            ..ScriptedTransport::idle()
        };

        let wakeup = test_wakeup_pipe();
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(20),
        )
        .expect("a would-block read is not a failure");

        assert!(
            events.is_empty(),
            "WouldBlock must leave the connection open and yield no events; got: {events:?}"
        );
        assert!(
            !state.closed_signaled,
            "WouldBlock must not signal the connection closed"
        );

        // The retry claim needs a later-read witness: a follow-up read that
        // returns real bytes must still be decoded on the open connection.
        transport
            .read_queue
            .borrow_mut()
            .push_back(Ok(vec![0, 0, 0, 0]));
        let events = poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(20),
        )
        .expect("a follow-up read on an open connection must not fail");
        assert!(
            events.iter().any(|e| matches!(e, DistEvent::Tick)),
            "the retried read path must still decode frames; got: {events:?}"
        );
    }

    /// A tick that only partially reaches the socket leaves the exact
    /// unwritten suffix queued -- it does not re-queue the whole frame.
    ///
    /// The tick used to go straight to the socket via `write_all`, whose
    /// contract on a short write is to return the error having already
    /// consumed the accepted bytes. The old timeout arm then pushed the
    /// *entire* four-byte tick into `write_buf`, so the peer received the
    /// accepted prefix twice and its length-prefixed framing desynchronised.
    /// Routing the tick through `write_buf` makes the accounting byte-exact.
    ///
    /// Fail-when-reverted: with the direct `write_all` + full re-queue, six
    /// bytes reach the transport instead of four.
    #[test]
    fn a_partially_written_tick_queues_only_its_unwritten_suffix() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        // Visible peer with an empty write buffer: the first `need_to_tick`
        // clause (`dist_util.erl:1231`) applies.
        let flags = DFlags::default().set(DFlag::Published);
        let mut state = make_state(flags, clock, t0);

        // The socket accepts two bytes, then reports WouldBlock.
        let mut transport = ScriptedTransport::partial_writes(2);

        FakeClock::advance(&shared, Duration::from_millis(60));

        let wakeup = test_wakeup_pipe();
        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("poll");

        // Drive the rest of the queued tick out. The clock does not advance,
        // so no second tick is due; this only flushes the residual.
        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("poll");

        assert_eq!(
            &*transport.written.borrow(),
            &[0u8, 0, 0, 0],
            "exactly one four-byte tick must reach the wire"
        );
        assert!(
            state.write_buf.is_empty(),
            "the tick residual must have drained"
        );
    }

    /// A tick for a hidden peer fires even while writes are pending, and must
    /// queue behind them rather than splice into the middle of a frame whose
    /// tail has not been flushed yet.
    ///
    /// `should_tick`'s hidden-peer clause (`need_to_tick(hidden, 0, _, _)`,
    /// `dist_util.erl:1235`) is the only way the tick and a non-empty
    /// `write_buf` coexist. A direct socket write there interleaves the tick's
    /// bytes with the queued frame's, and the peer's length-prefixed framing
    /// desynchronises.
    ///
    /// Fail-when-reverted: with the direct `write_all`, the socket accepts the
    /// tick's first two bytes ahead of the queued `0xCC`, so the wire carries
    /// `AA BB 00 00 ...` -- not a prefix of the intended order.
    #[test]
    fn a_hidden_peer_tick_queues_behind_pending_writes() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        // Hidden peer: `Published` deliberately absent.
        let mut state = make_state(DFlags::default(), clock, t0);

        // A frame tail the socket has not accepted yet.
        state.write_buf.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        FakeClock::advance(&shared, Duration::from_millis(60));

        // The socket takes two bytes per attempt and reports WouldBlock in
        // between, so the pending tail cannot drain in one go.
        let mut transport = ScriptedTransport::partial_writes(2);

        let wakeup = test_wakeup_pipe();
        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("poll");

        let intended = [0xAAu8, 0xBB, 0xCC, 0x00, 0x00, 0x00, 0x00];
        let written = transport.written.borrow().clone();
        assert!(
            intended.starts_with(&written),
            "the wire must carry a prefix of {intended:x?}; got {written:x?}"
        );
        assert_eq!(
            written.len() + state.write_buf.len(),
            intended.len(),
            "no byte may be dropped or duplicated between the socket and the queue"
        );
        // Byte-exact custody: what the socket has not accepted yet must be
        // exactly the intended tail, with the tick appended behind it.
        let expected_queue = &intended[written.len()..];
        assert_eq!(
            &state.write_buf[..],
            expected_queue,
            "the retained suffix must be exactly the unwritten tail {expected_queue:x?}; \
             got {:x?}",
            &state.write_buf[..]
        );
    }

    // -----------------------------------------------------------------------
    // Tick telemetry across deferred completion
    // -----------------------------------------------------------------------

    /// A transport that accepts a fixed total budget of write bytes, then
    /// blocks every further write until `unblock` is called. Lets a test
    /// split one frame across poll calls deterministically.
    struct BudgetWriteTransport {
        budget: Cell<usize>,
        blocked: Cell<bool>,
        written: RefCell<Vec<u8>>,
        fake_fd: FakeSocketFd,
    }

    impl BudgetWriteTransport {
        fn new(budget: usize) -> Self {
            Self {
                budget: Cell::new(budget),
                blocked: Cell::new(false),
                written: RefCell::new(Vec::new()),
                fake_fd: FakeSocketFd::new(),
            }
        }

        fn unblock(&self) {
            self.blocked.set(false);
            self.budget.set(16);
        }
    }

    impl io::Read for BudgetWriteTransport {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            // Nothing inbound; a non-blocking socket reports WouldBlock.
            Err(io::Error::from(io::ErrorKind::WouldBlock))
        }
    }

    impl io::Write for BudgetWriteTransport {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.blocked.get() || self.budget.get() == 0 {
                self.blocked.set(true);
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            let n = buf.len().min(self.budget.get());
            self.budget.set(self.budget.get() - n);
            if self.budget.get() == 0 {
                self.blocked.set(true);
            }
            self.written.borrow_mut().extend_from_slice(&buf[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl BlockingTransport for BudgetWriteTransport {
        fn set_nonblocking(&mut self, _nonblocking: bool) -> io::Result<()> {
            Ok(())
        }

        fn shutdown_write(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn socket_fd(&self) -> std::os::unix::io::BorrowedFd<'_> {
            self.fake_fd.borrow()
        }
    }

    /// A keepalive tick queued behind a partially-flushed buffer counts as
    /// sent (and emits `TickSent`) when the queue finally drains, not only
    /// when the tick step's own flush empties it in one pass.
    ///
    /// Fail-when-reverted: with the accounting only in the tick step, the
    /// deferred completion never increments `ticks_sent` and never publishes
    /// `TickSent`.
    #[test]
    fn deferred_tick_completion_counts_as_sent() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        // Accept exactly 2 write bytes total, so the 4-byte tick frame can
        // only half-leave the queue no matter how many flush attempts run.
        let mut transport = BudgetWriteTransport::new(2);
        let wakeup = test_wakeup_pipe();

        // Advance past tick_interval (200ms / 4 = 50ms) so the tick fires.
        FakeClock::advance(&shared, Duration::from_millis(60));
        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("first poll queues the tick");

        assert_eq!(
            state.write_buf.len(),
            2,
            "half the tick frame must remain queued"
        );
        assert_eq!(state.ticks_sent, 0, "nothing is on the wire yet");
        assert_eq!(
            state.pending_ticks, 1,
            "the queued tick must be marked in flight"
        );

        // Still blocked: the residual stays and nothing is counted.
        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("second poll keeps the residual queued");
        assert_eq!(state.ticks_sent, 0, "a queued tick is not a sent tick");

        // Release the socket: the opportunistic flush drains the residual and
        // the deferred tick completes.
        transport.unblock();
        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(5),
        )
        .expect("third poll completes the drain");

        assert!(state.write_buf.is_empty());
        assert_eq!(state.ticks_sent, 1, "the deferred tick must be counted");
        assert_eq!(state.pending_ticks, 0);
        let events = state.drain_lifecycle_events();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, DistConnectionEvent::TickSent)),
            "TickSent must be published on deferred completion",
        );
    }

    // -----------------------------------------------------------------------
    // send_blocking admission guards
    // -----------------------------------------------------------------------

    /// `send_blocking` refuses a connection whose closure has already been
    /// signalled, even though the codec is still present: no encode, no
    /// atom-cache advance, no write against the dead transport.
    ///
    /// Fail-when-reverted: with only the codec-presence check, the message is
    /// encoded and flushed to `Ok(())` on a dead connection.
    #[test]
    fn send_blocking_refuses_admission_after_closure_signalled() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        state.closed_signaled = true;
        let mut transport = ScriptedTransport::idle();
        let wakeup = test_wakeup_pipe();

        let msg = watermark_reg_send("dead_target", 32);
        let deadline = Instant::now() + Duration::from_secs(5);
        use std::os::unix::io::AsFd;
        let err = send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), msg, deadline)
            .expect_err("a closed connection must refuse admission");

        assert!(
            matches!(err, DriverError::Closed),
            "expected Closed, got: {err:?}"
        );
        assert_eq!(state.messages_sent, 0, "nothing may be encoded");
    }

    /// `send_blocking` with an already-expired deadline admits no new output:
    /// no encode, no queue insertion, no write attempt.
    ///
    /// Fail-when-reverted: without the entry check the message is admitted
    /// and an immediate complete drain returns `Ok(())`.
    #[test]
    fn send_blocking_refuses_admission_after_expired_deadline() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        let mut transport = ScriptedTransport::idle();
        let wakeup = test_wakeup_pipe();

        let msg = watermark_reg_send("late_target", 32);
        let deadline = Instant::now() - Duration::from_secs(1);
        use std::os::unix::io::AsFd;
        let err = send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), msg, deadline)
            .expect_err("an expired deadline must admit nothing");

        assert!(
            matches!(
                err,
                DriverError::Timeout {
                    stage: TimeoutStage::Write
                }
            ),
            "expected Timeout(Write), got: {err:?}"
        );
        assert_eq!(state.messages_sent, 0, "nothing may be encoded");
        assert!(state.write_buf.is_empty(), "nothing may be queued");
    }

    /// Staged inbound events must not starve a `send_blocking` wait: with
    /// events already queued, `poll` returns them before doing transport
    /// work, so the pre-fix requeue cycle spun on the same events without
    /// ever flushing the blocked write and ran out the deadline.
    ///
    /// Fail-when-reverted: with the events left in `event_queue`, the
    /// watermark wait short-circuits every internal poll and `send_blocking`
    /// returns `Timeout(Write)` although the socket is fully writable.
    #[test]
    fn send_blocking_makes_room_despite_staged_inbound_events() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        state.tick.max_pending_writes_bytes = 512;

        // Fill the queue to the watermark so admission is refused.
        state.write_buf.extend_from_slice(&vec![0u8; 512]);
        // Stage an inbound event: the handshake remainder shape that used to
        // pin the wait.
        state.event_queue.push_back(DistEvent::Tick);

        let mut transport = ScriptedTransport::idle();
        let wakeup = test_wakeup_pipe();

        let msg = watermark_reg_send("room_target", 32);
        let deadline = Instant::now() + Duration::from_secs(5);
        use std::os::unix::io::AsFd;
        send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), msg, deadline)
            .expect("the writable socket must drain the queue and admit the message");

        assert!(state.write_buf.is_empty());
        // The caller's staged event is still delivered, in FIFO order.
        assert!(
            matches!(state.event_queue.front(), Some(DistEvent::Tick)),
            "the staged event must survive the send; queue: {:?}",
            state.event_queue
        );
    }

    // -----------------------------------------------------------------------
    // send closure publication and backpressure sampling
    // -----------------------------------------------------------------------

    /// A terminal write failure in `send` publishes the closure transition
    /// once and refuses later admission, while keeping the typed write
    /// failure for the caller that hit it.
    ///
    /// Fail-when-reverted: with the guard left clear, the second `send`
    /// re-encodes against the failed transport and returns `Write` again.
    #[test]
    fn send_publishes_closure_once_on_terminal_write_error() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        let mut transport = ScriptedTransport::idle();
        transport.write_fail = true;

        let first = watermark_reg_send("fail_target", 32);
        let first_err = send(&mut state, &mut transport, first)
            .expect_err("the broken transport must fail the flush");
        assert!(
            matches!(first_err, DriverError::Write { .. }),
            "the typed write failure must survive, got: {first_err:?}"
        );
        assert!(state.closed_signaled, "closure must be signalled");
        assert_eq!(state.messages_sent, 1, "the refused message was encoded");
        assert!(
            state
                .event_queue
                .iter()
                .any(|e| matches!(e, DistEvent::Closed { .. })),
            "the follow-up Closed event must be queued for the caller's next poll"
        );

        let second = watermark_reg_send("fail_target", 32);
        let second_err = send(&mut state, &mut transport, second)
            .expect_err("a closed connection must refuse further sends");
        assert!(
            matches!(second_err, DriverError::Closed),
            "later admission must be refused with Closed, got: {second_err:?}"
        );
        assert_eq!(state.messages_sent, 1, "nothing further may be encoded");
    }

    /// A write queue that drains via `poll`'s opportunistic flush publishes
    /// `BackpressureRecovered` at the drain itself, instead of leaving the
    /// warning stuck until some later send samples the state.
    ///
    /// Fail-when-reverted: without the recovery sample on the flush path, the
    /// lifecycle stream never reports the recovery.
    #[test]
    fn poll_drain_publishes_backpressure_recovery() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        state.tick.max_pending_writes_bytes = 1000;

        // One 400-byte flush attempt per call, so `send` leaves most of the
        // message queued above the 500-byte warning threshold (50%).
        let mut transport = ScriptedTransport::partial_writes(400);
        let wakeup = test_wakeup_pipe();

        let big = watermark_reg_send("burst_target", 1000);
        send(&mut state, &mut transport, big).expect("send queues the burst");
        assert!(
            state.backpressure_warned,
            "the queued residual must cross the warning threshold"
        );
        let warned = state.drain_lifecycle_events();
        assert!(
            warned
                .iter()
                .any(|e| matches!(e, DistConnectionEvent::BackpressureWarning { .. })),
            "warning must be published; got {warned:?}"
        );

        // A writable socket: poll's opportunistic flush drains the queue.
        let mut drained_transport = ScriptedTransport::idle();
        poll(
            &mut state,
            &mut drained_transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(10),
        )
        .expect("poll drains the queue");

        assert!(state.write_buf.is_empty());
        assert!(!state.backpressure_warned, "recovery must be sampled");
        let recovered = state.drain_lifecycle_events();
        assert!(
            recovered
                .iter()
                .any(|e| matches!(e, DistConnectionEvent::BackpressureRecovered)),
            "BackpressureRecovered must be published on the drain; got {recovered:?}"
        );
    }

    // -----------------------------------------------------------------------
    // health_check custody across terminal exits
    // -----------------------------------------------------------------------

    /// A terminal exit from `health_check` preserves the application messages
    /// the probe window accepted plus the close event itself, in FIFO order,
    /// for the caller's next poll.
    ///
    /// Fail-when-reverted: the terminal arm drops `non_probe_buf` and the
    /// consumed `Closed` event, so the caller's next `poll` returns neither.
    #[test]
    fn health_check_terminal_exit_preserves_accepted_events() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        // The peer sends an unrelated application message, then closes.
        let inbound = inbound_regsend_frame(flags);
        let mut transport = ScriptedTransport::with_read(inbound);
        {
            let mut q = transport.read_queue.borrow_mut();
            q.push_back(Ok(Vec::new())); // EOF: peer closed cleanly
        }
        let wakeup = test_wakeup_pipe();

        let err = health_check(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(500),
        )
        .expect_err("the closed connection must fail the probe");

        assert!(
            matches!(err, DriverError::Closed),
            "expected Closed, got: {err:?}"
        );
        assert_eq!(state.event_queue.len(), 2, "both events must survive");
        assert!(
            matches!(state.event_queue.front(), Some(DistEvent::Message(_))),
            "the accepted message must come first; got {:?}",
            state.event_queue
        );
        assert!(
            matches!(state.event_queue.back(), Some(DistEvent::Closed { .. })),
            "the close event must come last; got {:?}",
            state.event_queue
        );
    }

    /// Encode a peer-side `Send` to `to` carrying `message`, the frame shape
    /// the probe's reply matcher matches on the legacy pid-addressed path.
    fn inbound_send_frame(flags: DFlags, to: Pid, message: Term) -> Vec<u8> {
        let mut peer = Connection::establish(flags, 7, 1);
        let msg = DistMessage::Send {
            to,
            message,
            trace_token: None,
        };
        peer.send(msg).expect("peer encodes Send")
    }

    /// The alias-tagged `{[alias|Mref], body}` reply frame a peer would send
    /// to the probe's pid, derived from the same identity arithmetic
    /// `health_check` uses (`probe_identity` with the fresh state's instance
    /// and the pre-send message counter).
    fn health_reply_frame(flags: DFlags, probe_pid: Pid, probe_ref: Ref, body: Term) -> Vec<u8> {
        let alias_atom: Atom = "alias".parse().expect("static valid atom");
        let tag = Term::List {
            elements: vec![Term::Atom(alias_atom)],
            tail: Box::new(Term::Reference(probe_ref)),
        };
        inbound_send_frame(flags, probe_pid, Term::Tuple(vec![tag, body]))
    }

    /// A reply correlated with the probe's alias but whose body is neither
    /// `{badrpc, _}` nor `erlang:node/0`'s answer (the peer's node name atom)
    /// fails the probe instead of masquerading as health success.
    ///
    /// Fail-when-reverted: the old classifier returned success for any
    /// non-badrpc body, so an arbitrary correlated atom reported a healthy
    /// peer.
    #[test]
    fn health_check_rejects_a_correlated_reply_that_is_not_the_node_name() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        let local_atom: Atom = "local@127.0.0.1".parse().expect("valid atom");
        let (probe_pid, probe_ref) = probe_identity(
            &local_atom,
            state.local_creation,
            state.instance,
            state.messages_sent.wrapping_add(1),
        );
        let frame = health_reply_frame(
            flags,
            probe_pid,
            probe_ref,
            Term::Atom("unrelated".parse().expect("valid atom")),
        );
        let mut transport = ScriptedTransport::with_read(frame);
        let wakeup = test_wakeup_pipe();

        let err = health_check(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(500),
        )
        .expect_err("a non-node reply body must fail the probe");
        assert!(
            matches!(err, DriverError::HealthCheckMismatch),
            "got: {err:?}"
        );
        // The mismatched reply is consumed by the probe, not delivered.
        assert!(state.event_queue.is_empty(), "got {:?}", state.event_queue);
    }

    /// The clean reply (body exactly the peer's node name atom, the result
    /// of `erlang:node/0` on the peer) completes the probe.
    #[test]
    fn health_check_accepts_the_peer_node_name_reply_body() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        let local_atom: Atom = "local@127.0.0.1".parse().expect("valid atom");
        let (probe_pid, probe_ref) = probe_identity(
            &local_atom,
            state.local_creation,
            state.instance,
            state.messages_sent.wrapping_add(1),
        );
        let peer_atom: Atom = "peer@127.0.0.1".parse().expect("valid atom");
        let frame = health_reply_frame(flags, probe_pid, probe_ref, Term::Atom(peer_atom));
        let mut transport = ScriptedTransport::with_read(frame);
        let wakeup = test_wakeup_pipe();

        health_check(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(500),
        )
        .expect("the clean node-name reply completes the probe");
    }

    /// `feed_remainder` applies the read loop's byte / message accounting to
    /// the bytes the peer pipelined after the handshake.
    ///
    /// Fail-when-reverted: counting only ticks left `bytes_received`,
    /// `messages_received`, and `last_event_at` untouched for pipelined
    /// post-handshake bytes, so statistics and the event clock silently
    /// missed traffic the connection did receive.
    #[test]
    fn feed_remainder_counts_bytes_and_messages_like_the_read_path() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);

        let remainder = inbound_regsend_frame(flags);
        state
            .feed_remainder(remainder.clone())
            .expect("a clean pipelined frame is accepted");

        let stats = state.stats();
        assert_eq!(
            stats.messages_received, 1,
            "the pipelined message is counted"
        );
        assert_eq!(
            stats.bytes_received,
            remainder.len() as u64,
            "the pipelined bytes are counted"
        );
        assert_eq!(
            state.last_event_at,
            Some(t0),
            "the event clock reflects the pipelined frame"
        );
        assert_eq!(state.last_read_at, t0, "the read clock reflects the bytes");
        assert!(
            matches!(state.event_queue.front(), Some(DistEvent::Message(_))),
            "the pipelined message is queued; got {:?}",
            state.event_queue
        );
    }

    /// A flush error in `send_blocking` must re-inject held inbound events in
    /// FIFO order and then publish `Closed` after them, refusing subsequent
    /// sends with `DriverError::Closed`.
    ///
    /// Fail-when-reverted: omitting `mark_closed` after `reinject_pending_events`
    /// leaves `closed_signaled == false`, queues no `DistEvent::Closed`, and lets
    /// a follow-up `send` encode another message.
    #[test]
    fn send_blocking_flush_error_marks_closed_after_reinjecting_pending_events() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        state.event_queue.push_back(DistEvent::Tick);

        let mut transport = ScriptedTransport::idle();
        transport.write_fail = true;
        let wakeup = test_wakeup_pipe();

        let msg = watermark_reg_send("flush_fail_target", 32);
        let deadline = Instant::now() + Duration::from_secs(5);
        let err = send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), msg, deadline)
            .expect_err("broken write must fail");
        assert!(matches!(err, DriverError::Write { .. }));
        assert!(state.closed_signaled);
        assert_eq!(state.event_queue.len(), 2);
        assert!(matches!(state.event_queue.front(), Some(DistEvent::Tick)));
        assert!(matches!(
            state.event_queue.back(),
            Some(DistEvent::Closed { .. })
        ));

        let second = watermark_reg_send("after_fail", 16);
        let err2 = send(&mut state, &mut transport, second)
            .expect_err("closed connection must refuse subsequent send");
        assert!(matches!(err2, DriverError::Closed));
    }

    /// A transport error that a TLS-style `write` defers ("callers will learn
    /// of permanent errors on the next call") surfaces on `send_blocking`'s
    /// post-drain flush instead of reporting socket-write success.
    ///
    /// Fail-when-reverted: without the flush, the drained plaintext queue
    /// reports `Ok` and the connection stays open despite the dead transport.
    #[test]
    fn send_blocking_surfaces_a_swallowed_transport_error_on_the_final_flush() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        let mut transport = ScriptedTransport::idle();
        transport.flush_fail = true;
        let wakeup = test_wakeup_pipe();

        let msg = watermark_reg_send("final_flush_fail_target", 32);
        let deadline = Instant::now() + Duration::from_secs(5);
        let err = send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), msg, deadline)
            .expect_err("the deferred transport error must fail the send");
        assert!(matches!(err, DriverError::Write { .. }), "got: {err:?}");
        assert!(
            state.closed_signaled,
            "a terminal flush error closes the connection"
        );
    }

    /// `WouldBlock` on the post-drain flush is pending TLS record output, not
    /// completion: the send stays in the deadline loop and retries the flush
    /// until the record layer drains, then succeeds.
    ///
    /// Fail-when-reverted: the old fall-through reported `Ok` on the first
    /// `WouldBlock` flush, reporting socket-write success while ciphertext was
    /// still pending inside the TLS layer.
    #[test]
    fn send_blocking_completes_once_tls_record_output_drains() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        let mut transport = ScriptedTransport::idle();
        transport.flush_would_block_once = true;
        let wakeup = test_wakeup_pipe();

        let msg = watermark_reg_send("final_flush_drain_target", 32);
        let deadline = Instant::now() + Duration::from_secs(5);
        send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), msg, deadline)
            .expect("record output drains after one retry; the send completes");
        assert!(
            !state.closed_signaled,
            "a draining flush must not close the connection"
        );
        // The completing retry must actually have run: the first flush
        // blocked, and a later flush succeeded. A send that returned without
        // retrying would observe exactly one flush call.
        assert!(
            transport.flush_calls >= 2,
            "the flush must be retried after the WouldBlock; got {} flush calls",
            transport.flush_calls
        );
    }

    /// Record output that frees exactly when the send's deadline has passed
    /// must NOT turn the expired send into success: the flush retry is gated
    /// on the deadline before it runs.
    ///
    /// Fail-when-reverted: an ungated retry flushes after expiry, succeeds,
    /// and reports `Ok(())` for a send whose deadline already passed.
    #[test]
    fn send_blocking_does_not_complete_a_retry_flush_after_expiry() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        state.event_queue.push_back(DistEvent::Tick);
        let mut transport = ScriptedTransport::idle();
        transport.flush_would_block_until = Some(Instant::now() + Duration::from_millis(60));
        let wakeup = test_wakeup_pipe();

        let msg = watermark_reg_send("flush_expiry_race_target", 32);
        let deadline = Instant::now() + Duration::from_millis(60);
        let err = send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), msg, deadline)
            .expect_err("an expired send must not succeed via a post-expiry flush");
        assert!(
            matches!(
                err,
                DriverError::Timeout {
                    stage: TimeoutStage::Write,
                }
            ),
            "got: {err:?}"
        );
        assert!(
            !state.closed_signaled,
            "an expired retry is backpressure, not a closed connection"
        );
        assert!(
            matches!(state.event_queue.front(), Some(DistEvent::Tick)),
            "staged events must be preserved across the timeout; got {:?}",
            state.event_queue
        );
    }

    /// Record output that never drains (`WouldBlock` on every flush) holds the
    /// send inside the deadline loop until it expires with
    /// `Timeout { stage: Write }`; the connection stays open and any events
    /// staged during the wait are preserved for the caller's next poll.
    ///
    /// Fail-when-reverted: the old fall-through returned `Ok(())` on the first
    /// blocked flush, reporting socket-write success despite the TLS layer
    /// holding the bytes forever.
    #[test]
    fn send_blocking_times_out_when_tls_record_output_never_drains() {
        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        state.event_queue.push_back(DistEvent::Tick);
        let mut transport = ScriptedTransport::idle();
        transport.flush_would_block = true;
        let wakeup = test_wakeup_pipe();

        let msg = watermark_reg_send("final_flush_stuck_target", 32);
        let deadline = Instant::now() + Duration::from_millis(120);
        let err = send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), msg, deadline)
            .expect_err("an undraining flush must time out, not report success");
        assert!(
            matches!(
                err,
                DriverError::Timeout {
                    stage: TimeoutStage::Write,
                }
            ),
            "got: {err:?}"
        );
        assert!(
            !state.closed_signaled,
            "a blocked flush is backpressure, not a closed connection"
        );
        assert!(
            matches!(state.event_queue.front(), Some(DistEvent::Tick)),
            "staged events must be preserved across the timeout; got {:?}",
            state.event_queue
        );
    }

    /// Multiple deferred ticks queued behind a stalled hidden-peer write are
    /// all counted on drain; `close()` accounts ticks that drain and clears
    /// ticks abandoned with an unflushed tail.
    ///
    /// Fail-when-reverted: a boolean `tick_flush_pending` collapses two queued
    /// ticks into `ticks_sent == 1`.
    #[test]
    fn multiple_deferred_ticks_count_on_drain_and_close_handles_pending_ticks() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        // Hidden peer (`Published` cleared) ticks even while writes are in flight
        // when nothing has been read since the last tick.
        let flags = DFlags::default().clear(DFlag::Published);
        let mut state = make_state(flags, clock, t0);
        let mut transport = BudgetWriteTransport::new(0);
        let wakeup = test_wakeup_pipe();

        // Queue two ticks across two tick intervals while writes are stalled.
        FakeClock::advance(&shared, Duration::from_millis(60));
        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(2),
        )
        .expect("first tick queued");
        FakeClock::advance(&shared, Duration::from_millis(60));
        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(2),
        )
        .expect("second tick queued");

        assert_eq!(state.pending_ticks, 2);
        assert_eq!(state.ticks_sent, 0);

        // Drain via close(): both ticks reach the wire and are counted.
        transport.unblock();
        close(&mut state, &mut transport).expect("close drains");
        assert_eq!(state.ticks_sent, 2);
        assert_eq!(state.pending_ticks, 0);
        let tick_events = state
            .drain_lifecycle_events()
            .into_iter()
            .filter(|e| matches!(e, DistConnectionEvent::TickSent))
            .count();
        assert_eq!(tick_events, 2);

        // Separate state: close() abandons an unflushed tick when write fails.
        let t1 = Instant::now();
        let (clock2, shared2) = FakeClock::new(t1);
        let mut state2 = make_state(flags, clock2, t1);
        let mut stalled = BudgetWriteTransport::new(0);
        FakeClock::advance(&shared2, Duration::from_millis(60));
        poll(
            &mut state2,
            &mut stalled,
            wakeup.rx.as_fd(),
            Duration::from_millis(2),
        )
        .expect("tick queued");
        assert_eq!(state2.pending_ticks, 1);

        let mut failing = ScriptedTransport::idle();
        failing.write_fail = true;
        let _ = close(&mut state2, &mut failing);
        assert_eq!(state2.ticks_sent, 0, "abandoned tick must not be counted");
        assert_eq!(state2.pending_ticks, 0, "pending_ticks must be cleared");
    }

    /// When `poll`'s Step 4 tick flush drops `write_buf` below the recovery
    /// threshold, `BackpressureRecovered` is published immediately.
    ///
    /// Fail-when-reverted: omitting `state.check_backpressure()` in Step 4
    /// leaves `backpressure_warned == true` when Step 3 only partially drained
    /// and Step 4 completes the drain.
    #[test]
    fn poll_tick_step_flush_publishes_backpressure_recovery() {
        let t0 = Instant::now();
        let (clock, shared) = FakeClock::new(t0);
        let flags = DFlags::default().clear(DFlag::Published);
        let mut state = make_state(flags, clock, t0);
        state.tick.max_pending_writes_bytes = 1000;
        // Start warned with 600 bytes queued (warn=500, recover=250).
        state.write_buf.extend_from_slice(&[0u8; 600]);
        state.backpressure_warned = true;
        let _ = state.drain_lifecycle_events();

        // Each `try_flush_write_buf` call writes at most 300 bytes and then
        // returns WouldBlock: Step 3 shrinks 600 -> 300 (still >= 250, stays
        // warned), then Step 4 queues a 4-byte tick (304) and writes 300 -> 4
        // (< 250, must publish BackpressureRecovered).
        let mut transport = ScriptedTransport::partial_writes(300);
        let wakeup = test_wakeup_pipe();
        FakeClock::advance(&shared, Duration::from_millis(60));
        poll(
            &mut state,
            &mut transport,
            wakeup.rx.as_fd(),
            Duration::from_millis(2),
        )
        .expect("poll succeeds");

        assert!(
            !state.backpressure_warned,
            "Step 4 drain must clear warning"
        );
        let events = state.drain_lifecycle_events();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, DistConnectionEvent::BackpressureRecovered)),
            "Step 4 flush must publish BackpressureRecovered; got {events:?}"
        );
    }

    /// When the watermark wait drains room only as `deadline` expires,
    /// `send_blocking` must return `Timeout(Write)` without encoding or
    /// admitting the message.
    ///
    /// Fail-when-reverted: without the post-watermark deadline re-check, the
    /// message is encoded and flushed to `Ok(())` past the deadline.
    #[test]
    fn send_blocking_rechecks_deadline_after_watermark_wait() {
        struct SlowDrainTransport {
            delay: Duration,
            fake_fd: FakeSocketFd,
        }
        impl io::Read for SlowDrainTransport {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::WouldBlock))
            }
        }
        impl io::Write for SlowDrainTransport {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                std::thread::sleep(self.delay);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl BlockingTransport for SlowDrainTransport {
            fn set_nonblocking(&mut self, _nonblocking: bool) -> io::Result<()> {
                Ok(())
            }
            fn shutdown_write(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn socket_fd(&self) -> std::os::unix::io::BorrowedFd<'_> {
                self.fake_fd.rx.as_fd()
            }
        }

        let t0 = Instant::now();
        let (clock, _shared) = FakeClock::new(t0);
        let flags = DFlags::default();
        let mut state = make_state(flags, clock, t0);
        state.tick.max_pending_writes_bytes = 64;
        state.write_buf.extend_from_slice(&[0u8; 64]);

        let mut transport = SlowDrainTransport {
            delay: Duration::from_millis(25),
            fake_fd: FakeSocketFd::new(),
        };
        let wakeup = test_wakeup_pipe();
        let deadline = Instant::now() + Duration::from_millis(10);
        let msg = watermark_reg_send("post_watermark_late", 16);

        let err = send_blocking(&mut state, &mut transport, wakeup.rx.as_fd(), msg, deadline)
            .expect_err("deadline expired during watermark drain");
        assert!(matches!(
            err,
            DriverError::Timeout {
                stage: TimeoutStage::Write
            }
        ));
        assert_eq!(state.messages_sent, 0, "expired call must not encode");
    }
}
