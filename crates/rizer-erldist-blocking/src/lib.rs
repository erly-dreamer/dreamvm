//! Synchronous TCP adapter for `rizer-erldist`.
//!
//! Drives the sans-io [`Handshake`] and [`Connection`] state machines over
//! `std::net::TcpStream`, owning the socket lifetime, the framing buffer,
//! the keepalive (tick) timer, and write coalescing. No runtime, no async,
//! no third-party socket abstractions.
//!
//! See `docs/crates/rizer-erldist-blocking.md` for full scope, performance
//! budget, and open questions. Reference: `lib/kernel/src/dist_util.erl`
//! (handshake and tick driver), `erts/emulator/beam/dist.h` (DFLAG table),
//! `erts/doc/guides/erl_dist_protocol.md` (wire-protocol spec).
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG over
//! `rizer-epmd-blocking` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use rizer_epmd_blocking::PortResponse;
use rizer_erldist::{Handshake, HandshakeEvent};
use rizer_symbols::NodeName;

// Re-export rizer-erldist public types so consumers do not need it as a direct
// dependency.
pub use rizer_erldist::{
    AuthStage, CloseReason, Connection, DFlag, DFlags, DistError, DistEvent, DistMessage,
    HandshakeIdentity, HandshakeRole, MonitorTarget, PeerInfo,
};

// Re-export AddressFamily from rizer-epmd-blocking.
pub use rizer_epmd_blocking::AddressFamily;

// ---------------------------------------------------------------------------
// Tick configuration
// ---------------------------------------------------------------------------

/// Keepalive (tick) configuration for a `DistConnection`.
///
/// Default values match OTP's `kernel.app.src` and `dist_util.erl` defaults:
/// 60-second `net_ticktime`, intensity 4 (tick every 15 s).
///
/// Reference: `lib/kernel/src/dist_util.erl` `setup_timer`, `con_loop`.
#[derive(Debug, Clone)]
pub struct TickConfig {
    /// How long without inbound data before the peer is declared dead.
    ///
    /// Default: 60 s. Matches OTP's `net_ticktime`.
    pub net_ticktime: Duration,
    /// Divisor controlling how often ticks are sent.
    ///
    /// `tick_interval = net_ticktime / tick_intensity`.
    /// Default: 4 (so ticks fire every 15 s by default).
    ///
    /// Must be in `4..=1000`; values outside this range cause
    /// [`connect`] to return [`DistBlockingError::InvalidTickConfig`].
    pub tick_intensity: u32,
    /// Maximum duration of a single inner read in [`DistConnection::poll`].
    ///
    /// Default: 1 s. Caps how long one `poll` iteration waits for bytes.
    pub poll_interval: Duration,
    /// Maximum bytes allowed to accumulate in the write buffer.
    ///
    /// Default: 16 MiB. Exceeding this causes
    /// [`DistBlockingError::WriteBufferFull`].
    pub max_pending_writes_bytes: usize,
}

impl Default for TickConfig {
    fn default() -> Self {
        Self {
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            poll_interval: Duration::from_secs(1),
            max_pending_writes_bytes: 16 * 1024 * 1024,
        }
    }
}

impl TickConfig {
    /// Compute `tick_interval = net_ticktime / tick_intensity`.
    ///
    /// This mirrors `dist_util.erl`'s formula.
    pub fn tick_interval(&self) -> Duration {
        self.net_ticktime / self.tick_intensity
    }
}

// ---------------------------------------------------------------------------
// ConnectOptions
// ---------------------------------------------------------------------------

/// Options for [`connect`].
///
/// Use `ConnectOptions::default()` for OTP-compatible defaults, or construct
/// with field syntax for custom values.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// Options passed through to the EPMD `port_please` lookup.
    ///
    /// The `epmd.port` and `epmd.address` fields control which EPMD daemon
    /// is queried. Defaults to `rizer_epmd_blocking::ConnectOptions::default()`.
    pub epmd: rizer_epmd_blocking::ConnectOptions,
    /// Timeout for the initial TCP connect to the peer node.
    ///
    /// Default: 10 s.
    pub connect_timeout: Duration,
    /// Address-family preference for the TCP connect to the peer node.
    ///
    /// Default: `Auto`.
    pub address_family: AddressFamily,
    /// Pre-resolved address for the peer node.
    ///
    /// When `Some`, DNS resolution of `peer.host()` is skipped and this
    /// address is used directly. The address is still subject to
    /// `address_family` filtering.
    ///
    /// Default: `None`.
    pub address: Option<IpAddr>,
    /// Keepalive and write-buffer parameters.
    ///
    /// Default: `TickConfig::default()`.
    pub tick: TickConfig,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            epmd: rizer_epmd_blocking::ConnectOptions::default(),
            connect_timeout: Duration::from_secs(10),
            address_family: AddressFamily::Auto,
            address: None,
            tick: TickConfig::default(),
        }
    }
}

impl ConnectOptions {
    /// Validate fields that have invariants not enforced by their types.
    fn validate(&self) -> Result<(), DistBlockingError> {
        let intensity = self.tick.tick_intensity;
        if !(4..=1000).contains(&intensity) {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "tick_intensity must be in the range 4..=1000 per dist_util.erl",
            });
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

/// Stage at which a timeout occurred on the distribution connection.
///
/// Distinct from `rizer_epmd_blocking::TimeoutStage`; the two enums live
/// in separate crates to keep crate-boundary hygiene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutStage {
    /// Timeout during TCP connect.
    Connect,
    /// Timeout during a socket write.
    Write,
    /// Timeout during a socket read.
    Read,
    /// Timeout during a handshake-phase write.
    HandshakeWrite,
    /// Timeout during a handshake-phase read.
    HandshakeRead,
}

impl fmt::Display for TimeoutStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect => write!(f, "connect"),
            Self::Write => write!(f, "write"),
            Self::Read => write!(f, "read"),
            Self::HandshakeWrite => write!(f, "handshake_write"),
            Self::HandshakeRead => write!(f, "handshake_read"),
        }
    }
}

/// Errors returned by the `rizer-erldist-blocking` adapter.
#[derive(Debug)]
pub enum DistBlockingError {
    /// The EPMD `port_please` call failed.
    EpmdLookup {
        /// The underlying EPMD adapter error.
        source: rizer_epmd_blocking::EpmdBlockingError,
    },
    /// The peer node is not registered with EPMD.
    PeerNotRegistered {
        /// The full node name that was not found.
        name: String,
    },
    /// DNS / address resolution failed for the peer host.
    Resolve {
        /// The hostname that failed to resolve.
        host: String,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// DNS resolved but no address matched the requested address family.
    NoAddress {
        /// The hostname that was resolved.
        host: String,
        /// The address-family filter that was applied.
        family: AddressFamily,
    },
    /// TCP connect to the peer failed.
    Connect {
        /// The address that was attempted.
        addr: SocketAddr,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// Writing to the socket failed.
    Write {
        /// The underlying I/O error.
        source: io::Error,
    },
    /// Reading from the socket failed.
    Read {
        /// The underlying I/O error.
        source: io::Error,
    },
    /// A timeout occurred at the given stage.
    Timeout {
        /// Which stage timed out.
        stage: TimeoutStage,
    },
    /// The peer closed the connection mid-handshake.
    ClosedDuringHandshake {
        /// The reason the connection closed.
        reason: CloseReason,
    },
    /// Cookie digest mismatch; the peer used a different cookie.
    AuthFailed {
        /// Which handshake stage produced the failure.
        stage: AuthStage,
    },
    /// The peer uses an older dist protocol version than v0.1 supports.
    PeerVersionTooOld {
        /// The version the peer reported, if it could be parsed.
        peer_supports: Option<u16>,
    },
    /// The peer did not set a flag that v0.1 requires.
    MissingMandatoryFlag {
        /// The flag that was absent.
        flag: DFlag,
    },
    /// The `Connection::feed_bytes` call returned a `BadFrame` event.
    DecodeAfterHandshake {
        /// The underlying state-machine error.
        source: DistError,
    },
    /// The internal write buffer exceeded `TickConfig::max_pending_writes_bytes`.
    WriteBufferFull {
        /// Current number of bytes queued in the write buffer.
        pending_bytes: usize,
    },
    /// No inbound data was received within `TickConfig::net_ticktime`.
    PeerNotResponding,
    /// `TickConfig::tick_intensity` is outside the required `4..=1000` range.
    InvalidTickConfig {
        /// Human-readable explanation.
        reason: &'static str,
    },
    /// Attempted to use a `DistConnection` that has already been closed via
    /// `into_inner`.
    Closed,
}

impl fmt::Display for DistBlockingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EpmdLookup { source } => {
                write!(f, "EPMD port lookup failed: {source}")
            }
            Self::PeerNotRegistered { name } => {
                write!(f, "peer node {name:?} is not registered with EPMD")
            }
            Self::Resolve { host, source } => {
                write!(f, "DNS resolution failed for {host:?}: {source}")
            }
            Self::NoAddress { host, family } => write!(
                f,
                "no {family} address found for {host:?} after DNS resolution"
            ),
            Self::Connect { addr, source } => {
                write!(f, "TCP connect to {addr} failed: {source}")
            }
            Self::Write { source } => write!(f, "socket write failed: {source}"),
            Self::Read { source } => write!(f, "socket read failed: {source}"),
            Self::Timeout { stage } => write!(f, "distribution {stage} timed out"),
            Self::ClosedDuringHandshake { reason } => {
                write!(f, "connection closed during handshake: {reason}")
            }
            Self::AuthFailed { stage } => {
                write!(f, "authentication failed at {stage} stage (bad cookie)")
            }
            Self::PeerVersionTooOld { peer_supports } => match peer_supports {
                Some(v) => {
                    write!(
                        f,
                        "peer supports dist version {v}; v0.1 requires v6 (OTP 23+)"
                    )
                }
                None => write!(
                    f,
                    "peer sent legacy 'n' packet (OTP 22 or earlier); requires OTP 23+"
                ),
            },
            Self::MissingMandatoryFlag { flag } => {
                write!(f, "peer is missing required capability flag {flag:?}")
            }
            Self::DecodeAfterHandshake { source } => {
                write!(f, "distribution frame decode error: {source}")
            }
            Self::WriteBufferFull { pending_bytes } => write!(
                f,
                "write buffer full: {pending_bytes} bytes pending \
                 (exceeds max_pending_writes_bytes)"
            ),
            Self::PeerNotResponding => write!(
                f,
                "peer not responding: no inbound data within net_ticktime"
            ),
            Self::InvalidTickConfig { reason } => {
                write!(f, "invalid tick configuration: {reason}")
            }
            Self::Closed => write!(f, "connection is already closed"),
        }
    }
}

impl std::error::Error for DistBlockingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::EpmdLookup { source } => Some(source),
            Self::Resolve { source, .. } => Some(source),
            Self::Connect { source, .. } => Some(source),
            Self::Write { source } => Some(source),
            Self::Read { source } => Some(source),
            Self::DecodeAfterHandshake { source } => Some(source),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// DistConnection
// ---------------------------------------------------------------------------

/// A fully-established Erlang distribution connection.
///
/// Owns the `TcpStream`, the post-handshake [`Connection`] state machine,
/// the keepalive tick timer, and the write coalescing buffer.
///
/// `DistConnection` is `Send` but not `Sync`: concurrent calls from multiple
/// threads require the caller to wrap with a `Mutex`. The adapter does not
/// spawn internal threads; the consumer drives the connection via
/// [`DistConnection::poll`].
///
/// Reference: `lib/kernel/src/dist_util.erl` `con_loop`.
#[derive(Debug)]
pub struct DistConnection {
    // Both are `Option` so `into_inner` can take ownership of both without
    // unsafe code. Invariant: both `Some` for the entire live lifetime; `None`
    // only after `into_inner` is called (at which point Drop is a no-op).
    socket: Option<TcpStream>,
    connection: Option<Connection>,
    peer_info: PeerInfo,
    negotiated_flags: DFlags,
    // Pre-allocated read buffer; reused across `poll` calls.
    read_buf: Vec<u8>,
    // Write coalescing buffer; bytes queued for transmission.
    write_buf: Vec<u8>,
    tick: TickConfig,
    // Bumped after any successful flush of non-tick bytes (or after a tick).
    last_write_at: Instant,
    // Bumped after any successful inbound read that produces bytes.
    last_read_at: Instant,
    // Events buffered between `poll` calls.
    event_queue: VecDeque<DistEvent>,
    // True after `DistEvent::Closed` has been emitted to a caller.
    // Once set, peer-drop detection sites return the canonical
    // `Err(DistBlockingError::Closed)` instead of re-emitting the event.
    closed_signaled: bool,
}

impl DistConnection {
    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// The capability flags negotiated during the handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }

    /// Encode `msg` and queue the resulting bytes for transmission.
    ///
    /// Attempts a best-effort flush immediately. Bytes that the OS does not
    /// accept (write would block) stay queued for the next [`DistConnection::poll`]
    /// call.
    ///
    /// Returns `Err(WriteBufferFull)` if the total queued bytes would exceed
    /// `TickConfig::max_pending_writes_bytes` after appending the encoded message.
    pub fn send(&mut self, msg: DistMessage) -> Result<(), DistBlockingError> {
        let conn = self.connection.as_mut().ok_or(DistBlockingError::Closed)?;

        let bytes = conn
            .send(msg)
            .map_err(|source| DistBlockingError::DecodeAfterHandshake { source })?;

        // Enforce the cap *before* extending the buffer so an overflow
        // does not corrupt write_buf state for subsequent calls.
        let projected = self.write_buf.len() + bytes.len();
        if projected > self.tick.max_pending_writes_bytes {
            return Err(DistBlockingError::WriteBufferFull {
                pending_bytes: projected,
            });
        }
        self.write_buf.extend_from_slice(&bytes);

        // Best-effort non-blocking flush.
        let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
        let saved = socket.write_timeout().ok().flatten();
        let _ = socket.set_write_timeout(Some(Duration::from_nanos(1)));
        let flushed = try_flush_write_buf(&mut self.write_buf, socket);
        let _ = socket.set_write_timeout(saved);

        match flushed {
            Ok(()) => {
                if self.write_buf.is_empty() {
                    self.last_write_at = Instant::now();
                }
            }
            Err(e) if is_timeout_error(&e) => {
                // Could not flush yet; bytes stay queued.
            }
            Err(e) => return Err(DistBlockingError::Write { source: e }),
        }

        Ok(())
    }

    /// Drive the connection for up to `timeout`.
    ///
    /// In one call:
    /// 1. Returns any buffered events immediately.
    /// 2. Checks the dead-peer deadline (`now - last_read_at > net_ticktime`).
    /// 3. Flushes the write buffer opportunistically.
    /// 4. Sends a tick frame if the tick interval has elapsed.
    /// 5. Reads available bytes from the socket.
    /// 6. Feeds read bytes through `Connection::feed_bytes`.
    /// 7. Loops until `timeout` elapses or at least one event is ready.
    ///
    /// Returns `Ok(Vec<DistEvent>)` -- possibly empty if `timeout` elapsed
    /// without inbound data. Returns `Err(PeerNotResponding)` if the dead-peer
    /// deadline fires.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError> {
        let deadline = Instant::now() + timeout;

        loop {
            // Step 1: drain event queue.
            if !self.event_queue.is_empty() {
                let events: Vec<DistEvent> = self.event_queue.drain(..).collect();
                return Ok(events);
            }

            // Step 2: dead-peer detection.
            let now = Instant::now();
            if now > self.last_read_at + self.tick.net_ticktime {
                return self.signal_closed_or_err(DistBlockingError::PeerNotResponding);
            }

            // Step 3: flush write buffer opportunistically.
            if !self.write_buf.is_empty() {
                let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
                let saved = socket.write_timeout().ok().flatten();
                let _ = socket.set_write_timeout(Some(Duration::from_nanos(1)));
                let flushed = try_flush_write_buf(&mut self.write_buf, socket);
                let _ = socket.set_write_timeout(saved);
                match flushed {
                    Ok(()) => {
                        if self.write_buf.is_empty() {
                            self.last_write_at = Instant::now();
                        }
                    }
                    Err(e) if is_timeout_error(&e) => {}
                    Err(e) => {
                        return self.signal_closed_or_err(DistBlockingError::Write { source: e });
                    }
                }
            }

            // Step 4: tick if needed.
            let tick_interval = self.tick.tick_interval();
            let now2 = Instant::now();
            if now2 >= self.last_write_at + tick_interval && self.write_buf.is_empty() {
                let tick_bytes = self
                    .connection
                    .as_mut()
                    .ok_or(DistBlockingError::Closed)?
                    .send_tick();
                let socket = self.socket.as_mut().ok_or(DistBlockingError::Closed)?;
                match socket.write_all(&tick_bytes) {
                    Ok(()) => {
                        self.last_write_at = Instant::now();
                    }
                    Err(e) if is_timeout_error(&e) => {
                        // Could not send tick; queue it.
                        self.write_buf.extend_from_slice(&tick_bytes);
                    }
                    Err(e) => {
                        return self.signal_closed_or_err(DistBlockingError::Write { source: e });
                    }
                }
            }

            // Step 5: compute read timeout and read.
            let now3 = Instant::now();
            let remaining = deadline.saturating_duration_since(now3);
            if remaining.is_zero() {
                return Ok(Vec::new());
            }

            let tick_deadline = self.last_write_at + tick_interval;
            let dead_deadline = self.last_read_at + self.tick.net_ticktime;

            let until_tick = tick_deadline.saturating_duration_since(now3);
            let until_dead = dead_deadline.saturating_duration_since(now3);

            // Cap the inner read timeout at the next deadline (tick or
            // dead-peer) so we wake up on time. A 1ms floor prevents
            // busy-spin when a deadline has already passed; we apply it
            // *after* the min so the cap actually constrains the wait.
            let read_timeout = remaining
                .min(self.tick.poll_interval)
                .min(until_tick)
                .min(until_dead)
                .max(Duration::from_millis(1));

            let read_result = match self.socket.as_mut() {
                Some(socket) => {
                    let _ = socket.set_read_timeout(Some(read_timeout));
                    socket.read(&mut self.read_buf)
                }
                None => return Err(DistBlockingError::Closed),
            };
            let n = match read_result {
                Ok(0) => {
                    // Peer closed the TCP connection cleanly.
                    return self.signal_closed_or_err(DistBlockingError::Read {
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
                    return self.signal_closed_or_err(DistBlockingError::Read { source: e });
                }
            };

            // Step 6: feed bytes. Bump last_read_at only when feed_bytes
            // produces at least one decoded event, so a peer dribbling
            // single-byte garbage (no complete frame, no tick) still
            // triggers dead-peer detection.
            let events = self
                .connection
                .as_mut()
                .ok_or(DistBlockingError::Closed)?
                .feed_bytes(&self.read_buf[..n]);

            if !events.is_empty() {
                self.last_read_at = Instant::now();
            }

            for event in events {
                if let DistEvent::BadFrame { source } = event {
                    return self
                        .signal_closed_or_err(DistBlockingError::DecodeAfterHandshake { source });
                }
                self.event_queue.push_back(event);
            }

            if self.event_queue.is_empty() && Instant::now() >= deadline {
                return Ok(Vec::new());
            }
        }
    }

    /// First-time-closure helper used at every peer-drop / channel-fault
    /// detection site in [`Self::poll`].
    ///
    /// On the first invocation, sets `closed_signaled` and returns
    /// `Ok(vec![..buffered events.., DistEvent::Closed])`, draining any
    /// events that were already queued so callers see the last batch of
    /// normal events followed by the close signal. On subsequent calls
    /// (which can only happen if a caller keeps polling after the close
    /// event was already delivered) returns the canonical `err`.
    fn signal_closed_or_err(
        &mut self,
        err: DistBlockingError,
    ) -> Result<Vec<DistEvent>, DistBlockingError> {
        if self.closed_signaled {
            return Err(err);
        }
        self.closed_signaled = true;
        self.event_queue.push_back(DistEvent::Closed);
        Ok(self.event_queue.drain(..).collect())
    }

    /// Flush pending writes and close the connection gracefully.
    ///
    /// Best-effort: tries to flush queued writes before calling
    /// `shutdown(Both)`. Returns `Err` if the flush or shutdown errors.
    ///
    /// The `Drop` impl calls this and ignores the result.
    pub fn close(mut self) -> Result<(), DistBlockingError> {
        self.close_in_place()
    }

    /// Surrender the underlying `TcpStream` and `Connection` to the caller.
    ///
    /// **Footgun**: disables `Drop`-based shutdown. The caller is responsible
    /// for ticking, flushing, and eventually closing the socket.
    pub fn into_inner(mut self) -> (TcpStream, Connection) {
        let socket = self
            .socket
            .take()
            .expect("into_inner called on already-closed DistConnection");
        let connection = self
            .connection
            .take()
            .expect("into_inner called on already-closed DistConnection");
        // Drop sees both as None and exits without touching anything.
        (socket, connection)
    }

    /// Internal close that works on `&mut self` so `Drop` can call it.
    fn close_in_place(&mut self) -> Result<(), DistBlockingError> {
        let socket = match self.socket.take() {
            Some(s) => s,
            None => return Ok(()), // already closed (into_inner or double-drop)
        };
        // Discard the connection state machine; it has no cleanup.
        let _ = self.connection.take();

        let mut sock = socket;
        if !self.write_buf.is_empty() {
            // Best-effort flush; ignore timeout errors.
            let _ = sock.set_write_timeout(Some(Duration::from_secs(1)));
            let _ = sock.write_all(&self.write_buf);
            self.write_buf.clear();
        }

        sock.shutdown(Shutdown::Both)
            .map_err(|source| DistBlockingError::Write { source })
    }
}

impl Drop for DistConnection {
    fn drop(&mut self) {
        let _ = self.close_in_place();
    }
}

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

/// A blocking control-plane adapter for dist-channel I/O.
///
/// Abstracts over [`DistConnection`] so the live-wrapper crates that drive
/// `rizer-rpc` can be exercised in unit tests with a recording mock instead
/// of a real TCP socket. The trait surface is the minimum each wrapper needs:
/// encode-and-send one [`DistMessage`], then poll for inbound [`DistEvent`]s
/// with a bounded timeout.
///
/// Production code uses the canonical impl for [`DistConnection`] below;
/// tests typically use `rizer_otp_harness::mock::MockAdapter` (gated behind
/// the `mock` feature on that crate).
pub trait Adapter {
    /// Errors this adapter can produce.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Encode and send a distribution message.
    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;

    /// Receive available events, blocking for at most `timeout`.
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, Self::Error>;
}

impl Adapter for DistConnection {
    type Error = DistBlockingError;

    fn send(&mut self, msg: DistMessage) -> Result<(), DistBlockingError> {
        DistConnection::send(self, msg)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError> {
        DistConnection::poll(self, timeout)
    }
}

// ---------------------------------------------------------------------------
// connect
// ---------------------------------------------------------------------------

/// Establish an Erlang distribution connection to `peer`.
///
/// Performs the full initiator setup in one call:
/// 1. EPMD `port_please` lookup to find the peer's distribution port.
/// 2. TCP connect to the peer.
/// 3. Full initiator distribution handshake.
/// 4. Returns a fully-established [`DistConnection`].
///
/// Returns `Err(PeerNotRegistered)` if the peer is not registered with EPMD.
/// Returns `Err(EpmdLookup)` if the EPMD query fails (daemon down, DNS, etc.).
///
/// Validates `options.tick.tick_intensity ∈ 4..=1000` before any I/O.
pub fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection, DistBlockingError> {
    options.validate()?;

    // Step 1: EPMD lookup.
    let port_response = rizer_epmd_blocking::port_please(peer.name(), peer.host(), &options.epmd)
        .map_err(|source| DistBlockingError::EpmdLookup { source })?;

    let node_reg = match port_response {
        PortResponse::Found(reg) => reg,
        PortResponse::NotFound { .. } => {
            return Err(DistBlockingError::PeerNotRegistered {
                name: peer.to_string(),
            });
        }
    };

    let peer_port = node_reg.port;

    // Step 2: resolve peer host and TCP connect.
    let peer_addr = resolve_peer(peer.host(), peer_port, options)?;

    let socket = TcpStream::connect_timeout(&peer_addr, options.connect_timeout).map_err(|e| {
        if is_timeout_error(&e) {
            DistBlockingError::Timeout {
                stage: TimeoutStage::Connect,
            }
        } else {
            DistBlockingError::Connect {
                addr: peer_addr,
                source: e,
            }
        }
    })?;

    // `peer_creation` from EPMD (stored on the NodeRegistration) is not
    // available (NodeRegistration has no creation field -- that's assigned by
    // EPMD internally). We pass 0; `Handshake::initiate` accepts it as
    // `_peer_creation` (unused in the wire encoding for the initiator path).
    run_handshake(socket, local, peer, cookie, options, 0)
}

/// Test helper: bypass EPMD and connect directly to a known address.
///
/// The public surface is always [`connect`]. This variant exists solely for
/// unit tests that need to wire a scripted dist harness without a full
/// scripted EPMD server.
///
/// **Not intended for production use.**
#[doc(hidden)]
pub fn connect_at(
    addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection, DistBlockingError> {
    options.validate()?;

    let socket = TcpStream::connect_timeout(&addr, options.connect_timeout).map_err(|e| {
        if is_timeout_error(&e) {
            DistBlockingError::Timeout {
                stage: TimeoutStage::Connect,
            }
        } else {
            DistBlockingError::Connect { addr, source: e }
        }
    })?;

    run_handshake(socket, local, peer, cookie, options, 0)
}

/// Run the initiator handshake over an already-connected `TcpStream`.
fn run_handshake(
    mut socket: TcpStream,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
    peer_creation_hint: u32,
) -> Result<DistConnection, DistBlockingError> {
    // Reuse connect_timeout as the per-syscall handshake-stage timeout:
    // the user's "I want the connection up within this duration" naturally
    // covers the handshake's five wire messages too. Reset to poll_interval
    // after the handshake completes.
    let hs_timeout = options.connect_timeout;
    socket
        .set_read_timeout(Some(hs_timeout))
        .map_err(|source| DistBlockingError::Read { source })?;
    socket
        .set_write_timeout(Some(hs_timeout))
        .map_err(|source| DistBlockingError::Write { source })?;

    let (mut handshake, initial_bytes) =
        Handshake::initiate(local.clone(), peer.clone(), cookie, peer_creation_hint);

    socket
        .write_all(&initial_bytes)
        .map_err(handshake_write_err)?;

    let mut read_buf = vec![0u8; 4096];

    // Run the handshake loop, breaking out with (PeerInfo, DFlags) on success.
    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = match socket.read(&mut read_buf) {
            Ok(0) => {
                return Err(DistBlockingError::ClosedDuringHandshake {
                    reason: CloseReason::Eof,
                });
            }
            Ok(n) => n,
            Err(e) if is_timeout_error(&e) => {
                return Err(DistBlockingError::Timeout {
                    stage: TimeoutStage::HandshakeRead,
                });
            }
            Err(source) => return Err(DistBlockingError::Read { source }),
        };

        let events = handshake.feed_bytes(&read_buf[..n]);

        for event in events {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    socket.write_all(&bytes).map_err(handshake_write_err)?;
                }
                HandshakeEvent::HandshakeComplete {
                    peer,
                    negotiated_flags,
                } => {
                    break 'hs (peer, negotiated_flags);
                }
                HandshakeEvent::AuthFailed { stage } => {
                    return Err(DistBlockingError::AuthFailed { stage });
                }
                HandshakeEvent::UnsupportedVersion { peer_supports } => {
                    return Err(DistBlockingError::PeerVersionTooOld { peer_supports });
                }
                HandshakeEvent::MissingMandatoryFlag { flag } => {
                    return Err(DistBlockingError::MissingMandatoryFlag { flag });
                }
                HandshakeEvent::Closed { reason } => {
                    return Err(DistBlockingError::ClosedDuringHandshake { reason });
                }
                // StatusAlive: state machine already emitted decline WriteBytes; loop.
                HandshakeEvent::StatusAlive { .. } => {}
                // DynamicNameAssigned: not initiated by us; loop.
                HandshakeEvent::DynamicNameAssigned { .. } => {}
            }
        }
    };

    // `into_connection` only fails before `HandshakeComplete` is observed;
    // we just observed that event in the loop above, so this is unreachable
    // by construction. Document the invariant via expect().
    let connection = handshake.into_connection().expect(
        "Handshake::into_connection invariant: HandshakeComplete was observed in the loop above",
    );

    // Steady-state timeouts.
    socket
        .set_read_timeout(Some(options.tick.poll_interval))
        .map_err(|source| DistBlockingError::Read { source })?;
    socket
        .set_write_timeout(Some(options.tick.poll_interval))
        .map_err(|source| DistBlockingError::Write { source })?;

    let now = Instant::now();
    Ok(DistConnection {
        socket: Some(socket),
        connection: Some(connection),
        peer_info,
        negotiated_flags,
        read_buf: vec![0u8; 4096],
        write_buf: Vec::new(),
        tick: options.tick.clone(),
        last_write_at: now,
        last_read_at: now,
        event_queue: VecDeque::new(),
        closed_signaled: false,
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Resolve a peer `host:port` to a `SocketAddr`, respecting address options.
fn resolve_peer(
    host: &str,
    port: u16,
    options: &ConnectOptions,
) -> Result<SocketAddr, DistBlockingError> {
    if let Some(ip) = options.address {
        let addr = SocketAddr::new(ip, port);
        let passes = match options.address_family {
            AddressFamily::V4 => addr.is_ipv4(),
            AddressFamily::V6 => addr.is_ipv6(),
            AddressFamily::Auto => true,
        };
        if !passes {
            return Err(DistBlockingError::NoAddress {
                host: host.to_owned(),
                family: options.address_family,
            });
        }
        return Ok(addr);
    }

    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|source| DistBlockingError::Resolve {
            host: host.to_owned(),
            source,
        })?
        .collect();

    let filtered: Vec<SocketAddr> = match options.address_family {
        AddressFamily::V4 => addrs.into_iter().filter(|a| a.is_ipv4()).collect(),
        AddressFamily::V6 => addrs.into_iter().filter(|a| a.is_ipv6()).collect(),
        AddressFamily::Auto => {
            let v4: Vec<_> = addrs.iter().filter(|a| a.is_ipv4()).copied().collect();
            if !v4.is_empty() {
                v4
            } else {
                addrs.into_iter().filter(|a| a.is_ipv6()).collect()
            }
        }
    };

    filtered
        .into_iter()
        .next()
        .ok_or_else(|| DistBlockingError::NoAddress {
            host: host.to_owned(),
            family: options.address_family,
        })
}

/// Write as much of `buf` as the socket accepts without blocking.
///
/// Successfully written bytes are drained from `buf`. Returns `Ok(())` when
/// `buf` is empty, or the I/O error if the write fails.
fn try_flush_write_buf(buf: &mut Vec<u8>, socket: &mut TcpStream) -> io::Result<()> {
    while !buf.is_empty() {
        match socket.write(buf) {
            Ok(0) => break,
            Ok(n) => {
                buf.drain(..n);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Map a handshake-phase write error to `DistBlockingError`.
fn handshake_write_err(e: io::Error) -> DistBlockingError {
    if is_timeout_error(&e) {
        DistBlockingError::Timeout {
            stage: TimeoutStage::HandshakeWrite,
        }
    } else {
        DistBlockingError::Write { source: e }
    }
}

/// Return `true` for OS-level timeout errors (`TimedOut` or `WouldBlock`).
fn is_timeout_error(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}
