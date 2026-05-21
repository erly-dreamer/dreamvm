//! Shared post-handshake driver for blocking distribution adapters.
//!
//! Exposes [`BlockingDistState`], [`DriverError`], and the driver functions
//! (`poll`, `send`, `send_blocking`, `health_check`, `close`).
//!
//! `pub` so the TLS adapter (`rizer-erldist-tls-blocking`) can wire a
//! `BlockingTransport for TlsStream` impl and delegate to the same loop.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rizer_erldist::{Connection, DFlags, DistEvent, DistMessage, NodeDownReason, PeerInfo};
use rizer_symbols::NodeName;

use crate::error::DistBlockingError;
use crate::events::{DistConnectionEvent, DistConnectionStats, TimeoutStage};
use crate::internal::{deadline_after, is_timeout_error};
use crate::tick::TickConfig;
use crate::transport::BlockingTransport;

pub(crate) const LIFECYCLE_QUEUE_CAPACITY: usize = 4096;

/// Process-unique incarnation counter for blocking dist connections.
///
/// Each [`BlockingDistState`] claims one value at construction. The
/// `health_check` probe uses it to synthesise a `from_pid` and reference that
/// are unique across connections, the way a real Erlang node never reuses a
/// pid or reference across process incarnations. The probe is synchronous
/// (one in-flight per connection, and the receive loop accepts the sole
/// inbound reply), so distinct identities are not required for correctness --
/// this keeps the wire identity faithful to a real node rather than reusing a
/// fixed `<node.0.0>` across every probe. Mirrors `rizer-rpc`'s
/// `NEXT_RPC_INSTANCE`.
static NEXT_DIST_INSTANCE: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// DriverError
// ---------------------------------------------------------------------------

/// Internal error type for the shared driver functions.
///
/// `pub` so the TLS adapter (`rizer-erldist-tls-blocking`) can write
/// `impl From<DriverError> for TlsDistBlockingError` without redefining the
/// shape. Consumers see the per-adapter error type (`DistBlockingError` or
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
        source: rizer_erldist::DistError,
    },
    /// `Connection::feed_bytes` returned a `BadFrame` event.
    DecodeAfterHandshake {
        /// The underlying state-machine error.
        source: rizer_erldist::DistError,
    },
    /// The write buffer would exceed `TickConfig::max_pending_writes_bytes`.
    WriteBufferFull {
        /// Bytes that would be pending after the rejected enqueue.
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

// ---------------------------------------------------------------------------
// BlockingDistState
// ---------------------------------------------------------------------------

/// Shared post-handshake state for blocking distribution adapters.
///
/// Holds every field that the driver loop needs except the transport itself.
/// The transport is kept outside so `DistConnection` (plaintext) and the
/// future `TlsDistConnection` (TLS) can own their transport-specific type
/// while delegating all I/O-loop logic here.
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
    pub(crate) write_buf: Vec<u8>,
    pub(crate) tick: TickConfig,
    /// Bumped after any successful flush of non-tick bytes (or after a tick).
    pub(crate) last_write_at: Instant,
    /// Bumped after any successful inbound read that produces at least one event.
    pub(crate) last_read_at: Instant,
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
    /// Local node identity; used by `health_check` to build a `from_pid` so
    /// the reply is addressed back to us, not to the peer's own node.
    pub(crate) local_node_name: NodeName,
    pub(crate) local_creation: u32,
    /// Process-unique incarnation slice, claimed from [`NEXT_DIST_INSTANCE`]
    /// at construction. Gives the `health_check` probe a `from_pid` /
    /// reference identity that is unique across connections.
    pub(crate) instance: u64,
}

impl BlockingDistState {
    /// Construct a fresh `BlockingDistState` from handshake outputs.
    ///
    /// The lifecycle queue is pre-seeded with `HandshakeBegin` +
    /// `HandshakeComplete` so consumers see both events regardless of whether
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
            write_buf: Vec::new(),
            tick,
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
            instance: NEXT_DIST_INSTANCE.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// The validated identity of the remote peer.
    pub fn peer_info(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// The capability flags negotiated during the dist handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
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
        let warn_threshold = cap * self.tick.backpressure_warn_pct as usize / 100;
        let recover_threshold = cap * self.tick.backpressure_recover_pct as usize / 100;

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

    /// First-time-closure helper used at every peer-drop detection site in
    /// `poll`.
    ///
    /// On the first call, sets `closed_signaled`, appends
    /// `DistEvent::Closed { reason }`, and returns `Ok` with all buffered
    /// events plus the close signal. On subsequent calls returns `Err(err)`.
    ///
    /// `reason` is the OTP-`nodedown_reason`-faithful cause; the caller passes
    /// it explicitly because it cannot be derived from `err` alone -- a
    /// `DriverError::Write` arises both from a failed *tick* send
    /// (`send_net_tick_failed`) and from a failed flush of queued *user* data
    /// (a dying connection, `connection_closed`), and the two are
    /// indistinguishable by error shape. The typed `err` still rides on the
    /// follow-up `Err(..)` for consumers that want the precise cause.
    pub(crate) fn signal_closed_or_err(
        &mut self,
        reason: NodeDownReason,
        err: DriverError,
    ) -> Result<Vec<DistEvent>, DriverError> {
        if self.closed_signaled {
            return Err(err);
        }
        self.closed_signaled = true;
        self.push_lifecycle(DistConnectionEvent::Closed);
        self.event_queue.push_back(DistEvent::Closed { reason });
        Ok(self.event_queue.drain(..).collect())
    }
}

// ---------------------------------------------------------------------------
// Private helpers
// ---------------------------------------------------------------------------

/// Hex-dump an outbound dist frame to stderr when `RIZER_DIST_HEXDUMP` is set.
///
/// The env-var gate keeps the hot path zero-overhead in production (a single
/// `std::env::var` check returns immediately when the var is unset). When the
/// var IS set, every outbound `DistMessage`'s encoded bytes are printed as a
/// single hex line tagged `[dist_send]`. Reach for this when investigating
/// wire-level protocol bugs against real OTP peers; the bytes can be diffed
/// against what OTP itself would emit for the equivalent logical send.
///
/// Limitation: tick frames are not captured (they go through the dedicated
/// `send_tick` path); only `DistMessage`-bearing frames appear.
fn maybe_hexdump_send(bytes: &[u8]) {
    if std::env::var("RIZER_DIST_HEXDUMP").is_ok() {
        let hex: String = bytes.iter().map(|b| format!("{:02x}", b)).collect();
        eprintln!("[dist_send] {} bytes: {}", bytes.len(), hex);
    }
}

/// Write as much of `buf` as the transport accepts without blocking.
///
/// Successfully written bytes are drained from `buf`. Returns `Ok(())` when
/// `buf` is empty, or the I/O error if the write fails.
fn try_flush_write_buf<T: BlockingTransport>(
    buf: &mut Vec<u8>,
    transport: &mut T,
) -> io::Result<()> {
    while !buf.is_empty() {
        match transport.write(buf) {
            Ok(0) => break,
            Ok(n) => {
                buf.drain(..n);
            }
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
/// 2. Checks the dead-peer deadline (`now - last_read_at > net_ticktime`).
/// 3. Flushes the write buffer opportunistically.
/// 4. Sends a tick frame if the tick interval has elapsed.
/// 5. Reads available bytes from the transport.
/// 6. Feeds read bytes through `Connection::feed_bytes`.
/// 7. Loops until `timeout` elapses or at least one event is ready.
///
/// Returns `Ok(Vec<DistEvent>)`, possibly empty if `timeout` elapsed
/// without inbound data. Returns `Err(PeerNotResponding)` if the dead-peer
/// deadline fires.
pub fn poll<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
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
        if now > state.last_read_at + state.tick.net_ticktime {
            return state.signal_closed_or_err(
                NodeDownReason::NetTickTimeout,
                DriverError::PeerNotResponding,
            );
        }

        // Step 3: flush write buffer opportunistically.
        if !state.write_buf.is_empty() {
            let saved = transport
                .write_timeout()
                .map_err(|source| DriverError::Write { source })?;
            let _ = transport.set_write_timeout(Some(Duration::from_nanos(1)));
            let flushed = try_flush_write_buf(&mut state.write_buf, transport);
            let _ = transport.set_write_timeout(saved);
            match flushed {
                Ok(()) => {
                    if state.write_buf.is_empty() {
                        state.last_write_at = state.tick.clock_now();
                    }
                }
                Err(e) if is_timeout_error(&e) => {}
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
        let tick_interval = state.tick.tick_interval();
        let now2 = state.tick.clock_now();
        if now2 >= state.last_write_at + tick_interval && state.write_buf.is_empty() {
            let tick_bytes = state
                .connection
                .as_mut()
                .ok_or(DriverError::Closed)?
                .send_tick();
            match transport.write_all(&tick_bytes) {
                Ok(()) => {
                    state.last_write_at = state.tick.clock_now();
                    state.ticks_sent += 1;
                    state.push_lifecycle(DistConnectionEvent::TickSent);
                }
                Err(e) if is_timeout_error(&e) => {
                    // Could not send tick; queue it.
                    state.write_buf.extend_from_slice(&tick_bytes);
                }
                Err(e) => {
                    // A dedicated keepalive-tick send failed.
                    return state.signal_closed_or_err(
                        NodeDownReason::SendNetTickFailed,
                        DriverError::Write { source: e },
                    );
                }
            }
        }

        // Step 5: compute read timeout and read.
        let now3 = Instant::now();
        let remaining = deadline.saturating_duration_since(now3);
        if remaining.is_zero() {
            return Ok(Vec::new());
        }

        let tick_deadline = state.last_write_at + tick_interval;
        let dead_deadline = state.last_read_at + state.tick.net_ticktime;

        let until_tick = tick_deadline.saturating_duration_since(now3);
        let until_dead = dead_deadline.saturating_duration_since(now3);

        // Cap the inner read timeout at the next deadline (tick or dead-peer)
        // so we wake up on time. A 1 ms floor prevents busy-spin when a
        // deadline has already passed; apply it after the min so the cap
        // actually constrains the wait.
        let read_timeout = remaining
            .min(state.tick.poll_interval)
            .min(until_tick)
            .min(until_dead)
            .max(Duration::from_millis(1));

        let _ = transport.set_read_timeout(Some(read_timeout));
        let n = match transport.read(&mut state.read_buf) {
            Ok(0) => {
                // Peer closed the TCP connection cleanly.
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
            Err(e) if is_timeout_error(&e) => {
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

        // Step 6: feed bytes. Bump `last_read_at` only when `feed_bytes`
        // produces at least one decoded event, so a peer dribbling single-byte
        // garbage (no complete frame, no tick) still triggers dead-peer detection.
        state.bytes_received += n as u64;

        let events = state
            .connection
            .as_mut()
            .ok_or(DriverError::Closed)?
            .feed_bytes(&state.read_buf[..n]);

        if !events.is_empty() {
            let clock_now = state.tick.clock_now();
            state.last_read_at = clock_now;
            state.last_event_at = Some(clock_now);
        }

        for event in events {
            match event {
                DistEvent::BadFrame { source } => {
                    // OTP folds a post-handshake decode failure into
                    // connection_closed (the connection process dies); the
                    // typed DistError survives on the follow-up Err.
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

/// Encode `msg` and queue the resulting bytes for transmission.
///
/// Attempts a best-effort non-blocking flush immediately. Bytes the OS does
/// not accept stay queued for the next `poll` call. Returns
/// `Err(WriteBufferFull)` if the total queued bytes would exceed
/// `TickConfig::max_pending_writes_bytes` after appending the encoded message.
pub fn send<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
    msg: DistMessage,
) -> Result<(), DriverError> {
    let conn = state.connection.as_mut().ok_or(DriverError::Closed)?;

    let bytes = conn
        .send(msg)
        .map_err(|source| DriverError::EncodeOnSend { source })?;

    maybe_hexdump_send(&bytes);

    // Enforce the cap before extending so an overflow does not corrupt
    // write_buf state for subsequent calls.
    let projected = state.write_buf.len() + bytes.len();
    if projected > state.tick.max_pending_writes_bytes {
        return Err(DriverError::WriteBufferFull {
            pending_bytes: projected,
        });
    }
    state.write_buf.extend_from_slice(&bytes);
    state.messages_sent += 1;
    state.bytes_sent += bytes.len() as u64;

    // Best-effort non-blocking flush.
    let saved = transport
        .write_timeout()
        .map_err(|source| DriverError::Write { source })?;
    let _ = transport.set_write_timeout(Some(Duration::from_nanos(1)));
    let flushed = try_flush_write_buf(&mut state.write_buf, transport);
    let _ = transport.set_write_timeout(saved);

    match flushed {
        Ok(()) => {
            if state.write_buf.is_empty() {
                state.last_write_at = state.tick.clock_now();
            }
        }
        Err(e) if is_timeout_error(&e) => {
            // Could not flush yet; bytes stay queued.
        }
        Err(e) => return Err(DriverError::Write { source: e }),
    }

    state.check_backpressure();

    Ok(())
}

/// Block until `msg` is fully written to the transport or `deadline` passes.
///
/// Encodes the message once, queues it, then loops flushing until the write
/// buffer drains or the deadline is reached. Returns
/// `Err(Timeout { stage: Write })` if the deadline expires before the buffer
/// drains.
pub fn send_blocking<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
    msg: DistMessage,
    deadline: Instant,
) -> Result<(), DriverError> {
    // Encode once.
    let conn = state.connection.as_mut().ok_or(DriverError::Closed)?;
    let bytes = conn
        .send(msg)
        .map_err(|source| DriverError::EncodeOnSend { source })?;

    maybe_hexdump_send(&bytes);

    // Check cap before queuing.
    let projected = state.write_buf.len() + bytes.len();
    if projected > state.tick.max_pending_writes_bytes {
        return Err(DriverError::WriteBufferFull {
            pending_bytes: projected,
        });
    }
    state.write_buf.extend_from_slice(&bytes);
    state.messages_sent += 1;
    state.bytes_sent += bytes.len() as u64;
    state.check_backpressure();

    // Flush loop.
    loop {
        if state.connection.is_none() {
            return Err(DriverError::Closed);
        }

        let saved = transport
            .write_timeout()
            .map_err(|source| DriverError::Write { source })?;
        let _ = transport.set_write_timeout(Some(Duration::from_nanos(1)));
        let res = try_flush_write_buf(&mut state.write_buf, transport);
        let _ = transport.set_write_timeout(saved);

        match res {
            Ok(()) if state.write_buf.is_empty() => {
                state.last_write_at = state.tick.clock_now();
                return Ok(());
            }
            Ok(()) if Instant::now() >= deadline => {
                return Err(DriverError::Timeout {
                    stage: TimeoutStage::Write,
                });
            }
            Ok(()) => {
                // Partial flush; keep looping with a short poll.
                let poll_dur = state
                    .tick
                    .poll_interval
                    .min(deadline.saturating_duration_since(Instant::now()));
                let _ = poll(state, transport, poll_dur);
            }
            Err(e) if is_timeout_error(&e) => {
                if Instant::now() >= deadline {
                    return Err(DriverError::Timeout {
                        stage: TimeoutStage::Write,
                    });
                }
                let poll_dur = state
                    .tick
                    .poll_interval
                    .min(deadline.saturating_duration_since(Instant::now()));
                let _ = poll(state, transport, poll_dur);
            }
            Err(e) => return Err(DriverError::Write { source: e }),
        }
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
/// zero-stripping cannot collapse it). Mirrors `rizer-rpc`'s `Rpc::new` /
/// `fresh_ref`.
///
/// Uniqueness is pairwise across instances, not anchored away from zero: the
/// first connection (`instance == 0`) does get `<node.0.0>` -- the same shape
/// the old fixed code gave *every* connection -- but no other connection
/// shares it, which is the property that matters.
fn probe_identity(
    local: &rizer_symbols::Atom,
    creation: u32,
    instance: u64,
    counter: u64,
) -> (rizer_symbols::Pid, rizer_symbols::Ref) {
    use rizer_symbols::{Pid, Ref};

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
/// Returns the elapsed round-trip time on success.
pub fn health_check<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
    timeout: Duration,
) -> Result<Duration, DriverError> {
    use rizer_etf::Term;
    use rizer_symbols::Atom;

    let deadline = deadline_after(timeout);
    let start = Instant::now();

    // Build a local atom for our node name so the reply is addressed back to
    // us over the dist connection, not to the peer's own node.
    let local_atom: Atom = state
        .local_node_name
        .to_string()
        .parse()
        .unwrap_or_else(|_| "nonode@nohost".parse().expect("static valid atom"));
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

    // Poll for the reply.
    loop {
        if Instant::now() >= deadline {
            return Err(DriverError::Timeout {
                stage: TimeoutStage::HealthCheck,
            });
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let poll_dur = state.tick.poll_interval.min(remaining);
        let events = poll(state, transport, poll_dur)?;

        for event in events {
            match event {
                DistEvent::Message(msg) => {
                    // Only *our* probe's reply counts as health evidence -- a
                    // reply addressed to this probe's alias. Accepting any
                    // inbound message (the prior behaviour) let unrelated
                    // traffic, and even a crashed-worker `badrpc` reply,
                    // masquerade as success. Unrelated messages are ignored;
                    // keep polling for the matching reply.
                    if health_reply_matches(
                        &msg,
                        &expected_alias,
                        &probe_self_pid,
                        &alias_atom_match,
                    ) {
                        return Ok(start.elapsed());
                    }
                }
                DistEvent::Tick => continue,
                DistEvent::UnsupportedOp { .. } => continue,
                DistEvent::BadFrame { .. } => {
                    // `poll` intercepts BadFrame via signal_closed_or_err and
                    // converts it to DistEvent::Closed before this arm is
                    // reached. Unreachable in practice; retained defensively.
                    return Err(DriverError::HealthCheckMismatch);
                }
                DistEvent::Closed { .. } => {
                    return Err(DriverError::Closed);
                }
            }
        }
    }
}

/// Does `msg` look like the rex reply to a health-check probe tagged with
/// `[alias | expected_alias]`?
///
/// Recognises the reply the same two ways `rizer-rpc`'s `on_event` does: the
/// canonical `DOP_ALIAS_SEND` addressed to our alias, and the legacy
/// pid-addressed `{[alias|Mref], Reply}` shape a pre-alias peer would use. (The
/// `AliasSend` arm is intentionally simpler than `rizer-rpc`'s -- it matches on
/// the alias alone, no body validation or index lookup, because a liveness
/// probe has exactly one outstanding alias and only needs "did rex reply to
/// *this* probe.") The point is to verify the probe got *its own* reply rather
/// than any inbound message -- which is how a crashed-worker `badrpc` reply
/// previously read as success.
///
/// The legacy arm covers both `Send` and `SendSender` (a pre-alias peer that
/// negotiated `DFLAG_SEND_SENDER` would use the latter). Against any
/// alias-aware peer the reply is always `AliasSend` -- OTP routes a message to
/// an external ref via `DOP_ALIAS_SEND` regardless of `SEND_SENDER` -- so the
/// legacy arms only matter for peers older than OTP 24.
fn health_reply_matches(
    msg: &DistMessage,
    expected_alias: &rizer_symbols::Ref,
    self_pid: &rizer_symbols::Pid,
    alias_atom: &rizer_symbols::Atom,
) -> bool {
    use rizer_etf::Term;

    match msg {
        // Canonical OTP-24+ alias reply: ALIAS_SEND addressed to our alias.
        DistMessage::AliasSend { alias, .. } => alias == expected_alias,
        // Legacy pre-alias peer: a pid-addressed Send / SendSender carrying
        // `{[alias|Mref], Reply}`.
        DistMessage::Send { to, message, .. } | DistMessage::SendSender { to, message, .. } => {
            if to != self_pid {
                return false;
            }
            let Term::Tuple(elements) = message else {
                return false;
            };
            if elements.len() != 2 {
                return false;
            }
            let Term::List {
                elements: head,
                tail,
            } = &elements[0]
            else {
                return false;
            };
            head.len() == 1
                && matches!(&head[0], Term::Atom(a) if a == alias_atom)
                && matches!(tail.as_ref(), Term::Reference(r) if r == expected_alias)
        }
        _ => false,
    }
}

/// Flush pending writes and close the connection gracefully.
///
/// Best-effort: tries to flush queued writes, then calls `shutdown_write`.
/// `Drop` impls call this and discard errors; the explicit `close` method on
/// `DistConnection` surfaces them.
pub fn close<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
) -> Result<(), DriverError> {
    // Discard the connection state machine; it has no cleanup.
    let _ = state.connection.take();

    if !state.write_buf.is_empty() {
        // Best-effort flush; ignore timeout errors.
        let _ = transport.set_write_timeout(Some(Duration::from_secs(1)));
        let _ = transport.write_all(&state.write_buf);
        state.write_buf.clear();
    }

    transport
        .shutdown_write()
        .map_err(|source| DriverError::Write { source })
}

#[cfg(test)]
mod tests {
    use super::{health_reply_matches, probe_identity};
    use rizer_erldist::DistMessage;
    use rizer_etf::Term;
    use rizer_symbols::{Atom, Pid, Ref};

    fn local() -> Atom {
        "me@127.0.0.1".parse().expect("valid atom")
    }

    fn a_ref(id: u32) -> Ref {
        Ref::new(local(), 1, &[id, 0, 0x8000_0000]).expect("valid ref")
    }

    fn a_pid(id: u32) -> Pid {
        Pid::new(local(), id, 0, 1)
    }

    #[test]
    fn reply_matcher_accepts_alias_send_to_our_alias() {
        let alias = a_ref(1);
        let me = a_pid(1);
        let alias_atom: Atom = "alias".parse().unwrap();
        let reply = DistMessage::AliasSend {
            from: a_pid(99),
            alias: alias.clone(),
            message: Term::Atom("peer@host".parse().unwrap()),
            trace_token: None,
        };
        assert!(health_reply_matches(&reply, &alias, &me, &alias_atom));
    }

    #[test]
    fn reply_matcher_ignores_alias_send_to_a_different_alias() {
        let alias = a_ref(1);
        let me = a_pid(1);
        let alias_atom: Atom = "alias".parse().unwrap();
        // Same shape, different alias -- not our probe's reply.
        let other = DistMessage::AliasSend {
            from: a_pid(99),
            alias: a_ref(2),
            message: Term::Atom("peer@host".parse().unwrap()),
            trace_token: None,
        };
        assert!(!health_reply_matches(&other, &alias, &me, &alias_atom));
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
        assert!(!health_reply_matches(&unrelated, &alias, &me, &alias_atom));
        // A Send addressed to a *different* pid is also not ours.
        let to_other = DistMessage::Send {
            to: a_pid(2),
            message: Term::Atom("noise".parse().unwrap()),
            trace_token: None,
        };
        assert!(!health_reply_matches(&to_other, &alias, &me, &alias_atom));
    }

    #[test]
    fn reply_matcher_accepts_legacy_send_and_send_sender() {
        let alias = a_ref(1);
        let me = a_pid(1);
        let alias_atom: Atom = "alias".parse().unwrap();
        // Legacy pre-alias reply: `{[alias|Mref], Reply}` to our pid.
        let tag = Term::List {
            elements: vec![Term::Atom(alias_atom.clone())],
            tail: Box::new(Term::Reference(alias.clone())),
        };
        let payload = Term::Tuple(vec![tag, Term::Atom("peer@host".parse().unwrap())]);
        let legacy_send = DistMessage::Send {
            to: me.clone(),
            message: payload.clone(),
            trace_token: None,
        };
        assert!(health_reply_matches(&legacy_send, &alias, &me, &alias_atom));
        let legacy_send_sender = DistMessage::SendSender {
            from: a_pid(99),
            to: me.clone(),
            message: payload,
            trace_token: None,
        };
        assert!(health_reply_matches(
            &legacy_send_sender,
            &alias,
            &me,
            &alias_atom
        ));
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

    #[test]
    fn successive_probes_on_one_connection_get_distinct_refs() {
        // Within a connection the per-call counter keeps each probe's tag
        // reference unique; the from-pid is stable (one process identity).
        let (pid_a, ref_a) = probe_identity(&local(), 1, 7, 1);
        let (pid_b, ref_b) = probe_identity(&local(), 1, 7, 2);
        assert_eq!(pid_a, pid_b, "same connection keeps one from-pid");
        assert_ne!(ref_a, ref_b, "successive probes get distinct references");
    }
}
