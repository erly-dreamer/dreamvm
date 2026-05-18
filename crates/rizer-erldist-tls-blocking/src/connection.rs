//! `TlsDistConnection` -- post-handshake distribution connection over TLS.
//!
//! Mirrors `DistConnection` in `rizer-erldist-blocking` with a
//! `rustls::StreamOwned<ClientConnection, TcpStream>` (or `ServerConnection`)
//! transport instead of a raw `TcpStream`.

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::time::{Duration, Instant};

use rizer_erldist::{Connection, DFlags, DistEvent, DistMessage, PeerInfo};
use rizer_erldist_blocking::{DistConnectionEvent, DistConnectionStats, TickConfig};

use crate::error::TlsDistBlockingError;

// Re-export Adapter so consumers can `use rizer_erldist_blocking::Adapter`
// or `use rizer_erldist_tls_blocking::Adapter` interchangeably.
pub use rizer_erldist::Adapter;

const LIFECYCLE_QUEUE_CAPACITY: usize = 4096;

// ---------------------------------------------------------------------------
// TlsDistConnectionStats
// ---------------------------------------------------------------------------

/// Cumulative statistics for a [`TlsDistConnection`], including the
/// negotiated TLS surface.
#[derive(Debug, Clone)]
pub struct TlsDistConnectionStats {
    /// Total bytes written to the TLS stream.
    pub bytes_sent: u64,
    /// Total bytes read from the TLS stream.
    pub bytes_received: u64,
    /// Total distribution messages sent.
    pub messages_sent: u64,
    /// Total distribution messages received.
    pub messages_received: u64,
    /// Total tick frames sent.
    pub ticks_sent: u64,
    /// Total tick frames received.
    pub ticks_received: u64,
    /// Instant of the last lifecycle event, if any.
    pub last_event_at: Option<Instant>,
    /// Instant the connection was established (post-handshake).
    pub connected_at: Instant,
    /// Current number of bytes queued in the write buffer.
    pub current_pending_write_bytes: usize,
    /// Capability flags negotiated during the dist handshake.
    pub negotiated_flags: DFlags,
    /// Atom cache statistics, if the connection uses an atom cache.
    pub atom_cache: Option<rizer_erldist::AtomCacheStats>,
    /// Negotiated TLS protocol version.
    pub tls_version: rustls::ProtocolVersion,
    /// Negotiated cipher suite.
    pub cipher_suite: rustls::SupportedCipherSuite,
}

// Derive from DistConnectionStats for the common fields.
impl From<&TlsDistConnectionStats> for DistConnectionStats {
    fn from(s: &TlsDistConnectionStats) -> Self {
        DistConnectionStats {
            bytes_sent: s.bytes_sent,
            bytes_received: s.bytes_received,
            messages_sent: s.messages_sent,
            messages_received: s.messages_received,
            ticks_sent: s.ticks_sent,
            ticks_received: s.ticks_received,
            last_event_at: s.last_event_at,
            connected_at: s.connected_at,
            current_pending_write_bytes: s.current_pending_write_bytes,
            negotiated_flags: s.negotiated_flags,
            atom_cache: s.atom_cache.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// TlsStream -- type-erased wrapper over client / server StreamOwned
// ---------------------------------------------------------------------------

/// Type-erased TLS stream that can be either client-side or server-side.
///
/// Using an enum avoids generics on `TlsDistConnection` while still keeping
/// the two concrete types separate at construction.
pub(crate) enum TlsStream {
    Client(rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>),
    Server(rustls::StreamOwned<rustls::ServerConnection, std::net::TcpStream>),
}

impl TlsStream {
    pub fn get_ref_tcp(&self) -> &std::net::TcpStream {
        match self {
            TlsStream::Client(s) => s.get_ref(),
            TlsStream::Server(s) => s.get_ref(),
        }
    }

    pub fn tls_version(&self) -> Option<rustls::ProtocolVersion> {
        match self {
            TlsStream::Client(s) => s.conn.protocol_version(),
            TlsStream::Server(s) => s.conn.protocol_version(),
        }
    }

    pub fn cipher_suite(&self) -> Option<rustls::SupportedCipherSuite> {
        match self {
            TlsStream::Client(s) => s.conn.negotiated_cipher_suite(),
            TlsStream::Server(s) => s.conn.negotiated_cipher_suite(),
        }
    }

    pub fn shutdown(&mut self) -> io::Result<()> {
        match self {
            TlsStream::Client(s) => s.get_ref().shutdown(Shutdown::Both),
            TlsStream::Server(s) => s.get_ref().shutdown(Shutdown::Both),
        }
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            TlsStream::Client(s) => s.read(buf),
            TlsStream::Server(s) => s.read(buf),
        }
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            TlsStream::Client(s) => s.write(buf),
            TlsStream::Server(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            TlsStream::Client(s) => s.flush(),
            TlsStream::Server(s) => s.flush(),
        }
    }
}

// ---------------------------------------------------------------------------
// TlsDistConnection
// ---------------------------------------------------------------------------

/// A fully-established Erlang distribution connection over TLS.
///
/// Owns the `rustls::StreamOwned`, the post-handshake [`Connection`] state
/// machine, the keepalive tick timer, and the write coalescing buffer.
///
/// Created by [`crate::connect`] (initiator) or [`crate::TlsListener::accept`]
/// (acceptor). The consumer cannot tell which role a `TlsDistConnection` was
/// established in; the post-handshake surface is identical.
///
/// Drive via `poll` / `send`. Implements [`Adapter`] so a consumer with a
/// generic driver that takes `impl Adapter` can swap transports without
/// code changes.
///
/// Reference: `lib/kernel/src/dist_util.erl` `con_loop`.
pub struct TlsDistConnection {
    stream: Option<TlsStream>,
    connection: Option<Connection>,
    peer_info: PeerInfo,
    negotiated_flags: DFlags,
    // Pre-allocated read buffer; reused across `poll` calls.
    read_buf: Vec<u8>,
    // Write coalescing buffer; bytes queued for transmission.
    write_buf: Vec<u8>,
    tick: TickConfig,
    last_write_at: Instant,
    last_read_at: Instant,
    event_queue: VecDeque<DistEvent>,
    lifecycle_queue: VecDeque<DistConnectionEvent>,
    closed_signaled: bool,
    bytes_sent: u64,
    bytes_received: u64,
    messages_sent: u64,
    messages_received: u64,
    ticks_sent: u64,
    ticks_received: u64,
    last_event_at: Option<Instant>,
    connected_at: Instant,
    backpressure_warned: bool,
    local_node_name: rizer_symbols::NodeName,
    local_creation: u32,
    // Captured once at construction from the TLS stream post-handshake.
    // The connection is only built after the TLS handshake completes, so
    // these are always populated.
    tls_version: rustls::ProtocolVersion,
    cipher_suite: rustls::SupportedCipherSuite,
}

impl fmt::Debug for TlsDistConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsDistConnection")
            .field("peer_info", &self.peer_info)
            .field("local_node_name", &self.local_node_name)
            .field("local_creation", &self.local_creation)
            .field("negotiated_flags", &self.negotiated_flags)
            .field("write_buf_len", &self.write_buf.len())
            .field("closed_signaled", &self.closed_signaled)
            .field("bytes_sent", &self.bytes_sent)
            .field("bytes_received", &self.bytes_received)
            .field("messages_sent", &self.messages_sent)
            .field("messages_received", &self.messages_received)
            .finish_non_exhaustive()
    }
}

impl TlsDistConnection {
    /// Construct a `TlsDistConnection` from its constituent parts.
    ///
    /// Called by `connect` and `TlsListener::accept` after both the TLS
    /// and dist handshakes complete.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build(
        stream: TlsStream,
        connection: Connection,
        peer_info: PeerInfo,
        negotiated_flags: DFlags,
        tick: TickConfig,
        now: Instant,
        local_node_name: rizer_symbols::NodeName,
        local_creation: u32,
    ) -> Self {
        let tls_version = stream
            .tls_version()
            .expect("TLS version invariant: connection only built after handshake completes");
        let cipher_suite = stream
            .cipher_suite()
            .expect("cipher suite invariant: connection only built after handshake completes");

        let mut lifecycle_queue = VecDeque::new();
        lifecycle_queue.push_back(DistConnectionEvent::HandshakeBegin);
        lifecycle_queue.push_back(DistConnectionEvent::HandshakeComplete {
            peer: peer_info.name.clone(),
            peer_creation: peer_info.creation,
        });

        TlsDistConnection {
            stream: Some(stream),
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
            tls_version,
            cipher_suite,
        }
    }

    // -----------------------------------------------------------------------
    // Accessors
    // -----------------------------------------------------------------------

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// The capability flags negotiated during the dist handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }

    /// The TLS protocol version negotiated during the TLS handshake.
    pub fn negotiated_tls_version(&self) -> rustls::ProtocolVersion {
        self.tls_version
    }

    /// The cipher suite negotiated during the TLS handshake.
    pub fn negotiated_cipher_suite(&self) -> rustls::SupportedCipherSuite {
        self.cipher_suite
    }

    /// Number of bytes currently queued in the write buffer.
    pub fn pending_write_bytes(&self) -> usize {
        self.write_buf.len()
    }

    /// Drain and return all queued lifecycle events.
    ///
    /// The internal queue is bounded at 4096 entries; the oldest entry is
    /// dropped when the queue is full. Call this periodically to avoid
    /// missing events under sustained load.
    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent> {
        self.lifecycle_queue.drain(..).collect()
    }

    /// Return a snapshot of cumulative connection statistics.
    pub fn stats(&self) -> TlsDistConnectionStats {
        TlsDistConnectionStats {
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
            tls_version: self.tls_version,
            cipher_suite: self.cipher_suite,
        }
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn push_lifecycle(&mut self, event: DistConnectionEvent) {
        if self.lifecycle_queue.len() >= LIFECYCLE_QUEUE_CAPACITY {
            self.lifecycle_queue.pop_front();
        }
        self.lifecycle_queue.push_back(event);
    }

    fn check_backpressure(&mut self) {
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

    fn signal_closed_or_err(
        &mut self,
        err: TlsDistBlockingError,
    ) -> Result<Vec<DistEvent>, TlsDistBlockingError> {
        if self.closed_signaled {
            return Err(err);
        }
        self.closed_signaled = true;
        self.push_lifecycle(DistConnectionEvent::Closed);
        self.event_queue.push_back(DistEvent::Closed);
        Ok(self.event_queue.drain(..).collect())
    }

    fn close_in_place(&mut self) -> Result<(), TlsDistBlockingError> {
        let mut stream = match self.stream.take() {
            Some(s) => s,
            None => return Ok(()),
        };
        let _ = self.connection.take();

        if !self.write_buf.is_empty() {
            // Best-effort flush; ignore errors during close.
            let _ = set_tcp_write_timeout(stream.get_ref_tcp(), Some(Duration::from_secs(1)));
            let _ = stream.write_all(&self.write_buf);
            self.write_buf.clear();
        }

        stream
            .shutdown()
            .map_err(|source| TlsDistBlockingError::Write { source })
    }

    // -----------------------------------------------------------------------
    // Public API
    // -----------------------------------------------------------------------

    /// Encode `msg` and queue the resulting bytes for transmission.
    ///
    /// Attempts a best-effort flush immediately. Bytes that the OS / TLS
    /// record layer does not accept stay queued for the next `poll` call.
    pub fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistBlockingError> {
        let conn = self
            .connection
            .as_mut()
            .ok_or(TlsDistBlockingError::Closed)?;

        let bytes = conn
            .send(msg)
            .map_err(|source| TlsDistBlockingError::EncodeOnSend { source })?;

        let projected = self.write_buf.len() + bytes.len();
        if projected > self.tick.max_pending_writes_bytes {
            return Err(TlsDistBlockingError::WriteBufferFull {
                pending_bytes: projected,
            });
        }
        self.write_buf.extend_from_slice(&bytes);
        self.messages_sent += 1;
        self.bytes_sent += bytes.len() as u64;

        // Best-effort non-blocking flush via a near-zero write timeout.
        if let Some(stream) = self.stream.as_mut() {
            set_tcp_write_timeout(stream.get_ref_tcp(), Some(Duration::from_nanos(1))).ok();
            let flushed = try_flush_tls(&mut self.write_buf, stream);
            set_tcp_write_timeout(stream.get_ref_tcp(), Some(self.tick.poll_interval)).ok();
            match flushed {
                Ok(()) => {
                    if self.write_buf.is_empty() {
                        self.last_write_at = Instant::now();
                    }
                }
                Err(e) if is_timeout_error(&e) => {}
                Err(e) => return Err(TlsDistBlockingError::Write { source: e }),
            }
        }

        self.check_backpressure();
        Ok(())
    }

    /// Send a minimal health-check probe to the peer's `rex` server and
    /// wait for a reply.
    ///
    /// Mirrors `DistConnection::health_check` -- sends a
    /// `{$gen_call, {FromPid, [alias|Mref]}, {call, erlang, node, [], none}}`
    /// `RegSend` to `rex` and waits for the first `DistEvent::Message` reply
    /// within `timeout`.
    pub fn health_check(&mut self, timeout: Duration) -> Result<Duration, TlsDistBlockingError> {
        use rizer_erldist::DistMessage;
        use rizer_etf::Term;
        use rizer_symbols::{Atom, Pid, Ref};

        let deadline = Instant::now() + timeout;
        let start = Instant::now();

        let local_atom: Atom = self
            .local_node_name
            .to_string()
            .parse()
            .unwrap_or_else(|_| "nonode@nohost".parse().expect("static valid atom"));
        let creation = self.local_creation;
        let from_pid = Pid::new(local_atom.clone(), 0, 0, creation);

        let tag_id = (self.messages_sent.wrapping_add(1) & 0xFFFF_FFFF) as u32;
        let ref_id =
            Ref::new(local_atom.clone(), creation, &[tag_id, 1]).expect("Ref::new invariant");

        let rex_atom: Atom = "rex".parse().expect("static valid atom");
        let call_atom: Atom = "call".parse().expect("static valid atom");
        let erlang_atom: Atom = "erlang".parse().expect("static valid atom");
        let node_atom: Atom = "node".parse().expect("static valid atom");
        let none_atom: Atom = "none".parse().expect("static valid atom");
        let gen_call_atom: Atom = "$gen_call".parse().expect("static valid atom");
        let alias_atom: Atom = "alias".parse().expect("static valid atom");

        let tag = Term::List {
            elements: vec![Term::Atom(alias_atom)],
            tail: Box::new(Term::Reference(ref_id)),
        };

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

        self.send(msg)?;

        loop {
            if Instant::now() >= deadline {
                return Err(TlsDistBlockingError::Timeout {
                    stage: crate::error::TimeoutStage::HealthCheck,
                });
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let poll_dur = self.tick.poll_interval.min(remaining);
            let events = self.poll(poll_dur)?;

            for event in events {
                match event {
                    DistEvent::Message(_) => return Ok(start.elapsed()),
                    DistEvent::Tick => continue,
                    DistEvent::UnsupportedOp { .. } => continue,
                    DistEvent::BadFrame { .. } => {
                        return Err(TlsDistBlockingError::HealthCheckMismatch);
                    }
                    DistEvent::Closed => return Err(TlsDistBlockingError::Closed),
                }
            }
        }
    }

    /// Drive the connection for up to `timeout`.
    ///
    /// Mirrors `DistConnection::poll`:
    /// 1. Returns any buffered events immediately.
    /// 2. Checks the dead-peer deadline.
    /// 3. Flushes the write buffer opportunistically.
    /// 4. Sends a tick frame if the tick interval has elapsed.
    /// 5. Reads available bytes from the TLS stream.
    /// 6. Feeds read bytes through `Connection::feed_bytes`.
    /// 7. Loops until `timeout` elapses or at least one event is ready.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, TlsDistBlockingError> {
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
                return self.signal_closed_or_err(TlsDistBlockingError::PeerNotResponding);
            }

            // Step 3: flush write buffer.
            if !self.write_buf.is_empty()
                && let Some(stream) = self.stream.as_mut()
            {
                set_tcp_write_timeout(stream.get_ref_tcp(), Some(Duration::from_nanos(1))).ok();
                let flushed = try_flush_tls(&mut self.write_buf, stream);
                set_tcp_write_timeout(stream.get_ref_tcp(), Some(self.tick.poll_interval)).ok();
                match flushed {
                    Ok(()) => {
                        if self.write_buf.is_empty() {
                            self.last_write_at = Instant::now();
                        }
                    }
                    Err(e) if is_timeout_error(&e) => {}
                    Err(e) => {
                        return self
                            .signal_closed_or_err(TlsDistBlockingError::Write { source: e });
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
                    .ok_or(TlsDistBlockingError::Closed)?
                    .send_tick();
                if let Some(stream) = self.stream.as_mut() {
                    match stream.write_all(&tick_bytes) {
                        Ok(()) => {
                            self.last_write_at = Instant::now();
                            self.ticks_sent += 1;
                            self.push_lifecycle(DistConnectionEvent::TickSent);
                        }
                        Err(e) if is_timeout_error(&e) => {
                            self.write_buf.extend_from_slice(&tick_bytes);
                        }
                        Err(e) => {
                            return self
                                .signal_closed_or_err(TlsDistBlockingError::Write { source: e });
                        }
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

            let read_timeout = remaining
                .min(self.tick.poll_interval)
                .min(until_tick)
                .min(until_dead)
                .max(Duration::from_millis(1));

            let read_result = match self.stream.as_mut() {
                Some(stream) => {
                    set_tcp_read_timeout(stream.get_ref_tcp(), Some(read_timeout)).ok();
                    stream.read(&mut self.read_buf)
                }
                None => return Err(TlsDistBlockingError::Closed),
            };

            let n = match read_result {
                Ok(0) => {
                    return self.signal_closed_or_err(TlsDistBlockingError::Read {
                        source: io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "peer closed the TLS connection",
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
                    return self.signal_closed_or_err(TlsDistBlockingError::Read { source: e });
                }
            };

            self.bytes_received += n as u64;

            let events = self
                .connection
                .as_mut()
                .ok_or(TlsDistBlockingError::Closed)?
                .feed_bytes(&self.read_buf[..n]);

            if !events.is_empty() {
                let clock_now = Instant::now();
                self.last_read_at = clock_now;
                self.last_event_at = Some(clock_now);
            }

            for event in events {
                match event {
                    DistEvent::BadFrame { source } => {
                        return self.signal_closed_or_err(
                            TlsDistBlockingError::DecodeAfterHandshake { source },
                        );
                    }
                    DistEvent::Tick => {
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

            if self.event_queue.is_empty() && Instant::now() >= deadline {
                return Ok(Vec::new());
            }
        }
    }

    /// Flush pending writes and close the TLS connection gracefully.
    pub fn close(mut self) -> Result<(), TlsDistBlockingError> {
        self.close_in_place()
    }
}

impl Drop for TlsDistConnection {
    fn drop(&mut self) {
        let _ = self.close_in_place();
    }
}

impl Adapter for TlsDistConnection {
    type Error = TlsDistBlockingError;

    fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistBlockingError> {
        TlsDistConnection::send(self, msg)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, TlsDistBlockingError> {
        TlsDistConnection::poll(self, timeout)
    }
}

// ---------------------------------------------------------------------------
// I/O helpers
// ---------------------------------------------------------------------------

/// Write as much of `buf` as the TLS stream accepts without blocking.
///
/// Drains successfully written bytes from `buf`. Returns `Ok(())` when
/// `buf` is empty, or the I/O error if the write fails.
fn try_flush_tls(buf: &mut Vec<u8>, stream: &mut TlsStream) -> io::Result<()> {
    while !buf.is_empty() {
        match stream.write(buf) {
            Ok(0) => break,
            Ok(n) => {
                buf.drain(..n);
            }
            Err(e) => return Err(e),
        }
    }
    // Flush the TLS record layer.
    if buf.is_empty() {
        stream.flush()?;
    }
    Ok(())
}

/// Return `true` for OS-level timeout errors.
pub(crate) fn is_timeout_error(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// Set read timeout on the underlying `TcpStream`.
fn set_tcp_read_timeout(tcp: &std::net::TcpStream, dur: Option<Duration>) -> io::Result<()> {
    tcp.set_read_timeout(dur)
}

/// Set write timeout on the underlying `TcpStream`.
fn set_tcp_write_timeout(tcp: &std::net::TcpStream, dur: Option<Duration>) -> io::Result<()> {
    tcp.set_write_timeout(dur)
}
