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
use std::time::{Duration, Instant};

use rizer_erldist::{Connection, DFlags, DistEvent, DistMessage, PeerInfo};
use rizer_symbols::NodeName;

use crate::error::DistBlockingError;
use crate::events::{DistConnectionEvent, DistConnectionStats, TimeoutStage};
use crate::internal::{deadline_after, is_timeout_error};
use crate::tick::TickConfig;
use crate::transport::BlockingTransport;

pub(crate) const LIFECYCLE_QUEUE_CAPACITY: usize = 4096;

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
    /// On the first call, sets `closed_signaled`, appends `DistEvent::Closed`
    /// to the event queue, and returns `Ok` with all buffered events plus the
    /// close signal. On subsequent calls returns `Err(err)`.
    pub(crate) fn signal_closed_or_err(
        &mut self,
        err: DriverError,
    ) -> Result<Vec<DistEvent>, DriverError> {
        if self.closed_signaled {
            return Err(err);
        }
        self.closed_signaled = true;
        self.push_lifecycle(DistConnectionEvent::Closed);
        self.event_queue.push_back(DistEvent::Closed);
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
            return state.signal_closed_or_err(DriverError::PeerNotResponding);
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
                    return state.signal_closed_or_err(DriverError::Write { source: e });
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
                    return state.signal_closed_or_err(DriverError::Write { source: e });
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
                return state.signal_closed_or_err(DriverError::Read {
                    source: io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "peer closed the connection",
                    ),
                });
            }
            Ok(n) => n,
            Err(e) if is_timeout_error(&e) => {
                if Instant::now() >= deadline {
                    return Ok(Vec::new());
                }
                continue;
            }
            Err(e) => {
                return state.signal_closed_or_err(DriverError::Read { source: e });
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
                    return state
                        .signal_closed_or_err(DriverError::DecodeAfterHandshake { source });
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

/// Send a health-check probe to the peer's `rex` server and wait for a reply.
///
/// Sends a `{$gen_call, {FromPid, Tag}, {call, erlang, node, [], none}}`
/// `RegSend` to `rex` and polls for the matching reply within `timeout`.
///
/// Returns the elapsed round-trip time on success.
pub fn health_check<T: BlockingTransport>(
    state: &mut BlockingDistState,
    transport: &mut T,
    timeout: Duration,
) -> Result<Duration, DriverError> {
    use rizer_etf::Term;
    use rizer_symbols::{Atom, Pid, Ref};

    let deadline = deadline_after(timeout);
    let start = Instant::now();

    // Build a local Pid for the from field. Use our own node name and
    // creation so the reply is addressed back to us over the dist connection,
    // not to the peer's own node.
    let local_atom: Atom = state
        .local_node_name
        .to_string()
        .parse()
        .unwrap_or_else(|_| "nonode@nohost".parse().expect("static valid atom"));
    let creation = state.local_creation;
    let from_pid = Pid::new(local_atom.clone(), 0, 0, creation);

    // Build a unique reference as the call tag. Use a simple counter derived
    // from stats for uniqueness.
    let tag_id = (state.messages_sent.wrapping_add(1) & 0xFFFF_FFFF) as u32;
    let ref_id = Ref::new(local_atom.clone(), creation, &[tag_id, 1])
        .expect("Ref::new invariant: ids has 2 elements");

    let rex_atom: Atom = "rex".parse().expect("static valid atom");
    let call_atom: Atom = "call".parse().expect("static valid atom");
    let erlang_atom: Atom = "erlang".parse().expect("static valid atom");
    let node_atom: Atom = "node".parse().expect("static valid atom");
    let none_atom: Atom = "none".parse().expect("static valid atom");
    let gen_call_atom: Atom = "$gen_call".parse().expect("static valid atom");
    let alias_atom: Atom = "alias".parse().expect("static valid atom");

    // OTP-canonical gen:call Tag is the improper list `[alias|Mref]`
    // (gen.erl:251-262); a bare Ref happens to work today against rex
    // because the receive loop below accepts any inbound message, but
    // when ref-matching is added (scope doc Open Q4) the Tag must match
    // OTP's shape exactly. Encode it correctly from the start.
    let tag = Term::List {
        elements: vec![Term::Atom(alias_atom)],
        tail: Box::new(Term::Reference(ref_id)),
    };

    // {$gen_call, {FromPid, [alias|Mref]}, {call, erlang, node, [], none}}
    let probe = Term::Tuple(vec![
        Term::Atom(gen_call_atom),
        Term::Tuple(vec![Term::Pid(from_pid.clone()), tag]),
        Term::Tuple(vec![
            Term::Atom(call_atom),
            Term::Atom(erlang_atom),
            Term::Atom(node_atom),
            Term::Nil,
            Term::Atom(none_atom),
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
                DistEvent::Message(_) => {
                    // Any message reply is accepted as health evidence.
                    // Strict tag matching would require ETF round-trip on the
                    // reply; accept first message as health signal.
                    return Ok(start.elapsed());
                }
                DistEvent::Tick => continue,
                DistEvent::UnsupportedOp { .. } => continue,
                DistEvent::BadFrame { .. } => {
                    // `poll` intercepts BadFrame via signal_closed_or_err and
                    // converts it to DistEvent::Closed before this arm is
                    // reached. Unreachable in practice; retained for when
                    // ref-matching is added (scope doc Open Q4).
                    return Err(DriverError::HealthCheckMismatch);
                }
                DistEvent::Closed => {
                    return Err(DriverError::Closed);
                }
            }
        }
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
