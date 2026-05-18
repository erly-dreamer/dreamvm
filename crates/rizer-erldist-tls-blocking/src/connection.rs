//! `TlsDistConnection` -- post-handshake distribution connection over TLS.
//!
//! Thin wrapper around `rizer_erldist_blocking::BlockingDistState` and the
//! shared driver functions. The transport-specific type `TlsStream` lives here
//! alongside the `BlockingTransport` impl that lets the shared driver operate
//! over it.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr};
use std::time::{Duration, Instant};

use rizer_erldist::{DFlags, DistEvent, DistMessage, PeerInfo};
use rizer_erldist_blocking::{BlockingTransport, DistConnectionEvent, DistConnectionStats};

use crate::error::TlsDistBlockingError;

// Re-export Adapter so consumers can `use rizer_erldist_tls_blocking::Adapter`
// interchangeably with `use rizer_erldist::Adapter`.
pub use rizer_erldist::Adapter;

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

/// Convert the TLS stats snapshot to the common plaintext-compatible shape.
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

impl BlockingTransport for TlsStream {
    fn set_read_timeout(&mut self, t: Option<Duration>) -> io::Result<()> {
        match self {
            TlsStream::Client(s) => s.sock.set_read_timeout(t),
            TlsStream::Server(s) => s.sock.set_read_timeout(t),
        }
    }

    fn set_write_timeout(&mut self, t: Option<Duration>) -> io::Result<()> {
        match self {
            TlsStream::Client(s) => s.sock.set_write_timeout(t),
            TlsStream::Server(s) => s.sock.set_write_timeout(t),
        }
    }

    fn write_timeout(&self) -> io::Result<Option<Duration>> {
        match self {
            TlsStream::Client(s) => s.sock.write_timeout(),
            TlsStream::Server(s) => s.sock.write_timeout(),
        }
    }

    fn peer_addr(&self) -> io::Result<SocketAddr> {
        match self {
            TlsStream::Client(s) => s.sock.peer_addr(),
            TlsStream::Server(s) => s.sock.peer_addr(),
        }
    }

    /// Half-close the write side of the connection.
    ///
    /// rustls's `StreamOwned` does not expose a direct half-close. The
    /// canonical graceful shutdown for TLS is: send a `close_notify` alert,
    /// flush it to the peer, then half-close the underlying TCP write side.
    /// `conn.send_close_notify()` queues the alert;
    /// `conn.complete_io(&mut sock)` drives it onto the wire.
    /// The TCP `shutdown(Write)` signals EOF on the plaintext side after the
    /// TLS record is flushed. OTP's `ssl:close` handles the inbound
    /// `close_notify` correctly.
    fn shutdown_write(&mut self) -> io::Result<()> {
        match self {
            TlsStream::Client(s) => {
                s.conn.send_close_notify();
                let _ = s.conn.complete_io(&mut s.sock);
                s.sock.shutdown(Shutdown::Write)
            }
            TlsStream::Server(s) => {
                s.conn.send_close_notify();
                let _ = s.conn.complete_io(&mut s.sock);
                s.sock.shutdown(Shutdown::Write)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// TlsDistConnection
// ---------------------------------------------------------------------------

/// A fully-established Erlang distribution connection over TLS.
///
/// Owns the `TlsStream` transport and delegates all post-handshake I/O loop
/// logic to the shared `rizer_erldist_blocking::driver` module via
/// [`BlockingDistState`]. The TLS-specific snapshot fields
/// (`tls_version`, `cipher_suite`) are cached at construction from the
/// post-handshake stream state.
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
    // `Option` so `Drop` can take ownership without unsafe code.
    // Invariant: `Some` for the entire live lifetime; `None` only after
    // `close` or `drop` runs.
    stream: Option<TlsStream>,
    state: rizer_erldist_blocking::BlockingDistState,
    // TLS-specific snapshot fields captured once at construction from the
    // post-handshake stream; the connection is only built after the TLS
    // handshake completes so these are always populated.
    tls_version: rustls::ProtocolVersion,
    cipher_suite: rustls::SupportedCipherSuite,
}

impl fmt::Debug for TlsDistConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsDistConnection")
            .field("peer_info", &self.state.peer_info)
            .field("negotiated_flags", &self.state.negotiated_flags)
            .field("write_buf_len", &self.state.write_buf.len())
            .field("tls_version", &self.tls_version)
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
        state: rizer_erldist_blocking::BlockingDistState,
    ) -> Self {
        let tls_version = stream
            .tls_version()
            .expect("TLS version invariant: connection only built after handshake completes");
        let cipher_suite = stream
            .cipher_suite()
            .expect("cipher suite invariant: connection only built after handshake completes");

        TlsDistConnection {
            stream: Some(stream),
            state,
            tls_version,
            cipher_suite,
        }
    }

    // -----------------------------------------------------------------------
    // Accessors
    // -----------------------------------------------------------------------

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.state.peer_info
    }

    /// The capability flags negotiated during the dist handshake.
    pub fn negotiated_flags(&self) -> DFlags {
        self.state.negotiated_flags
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
        self.state.write_buf.len()
    }

    /// Drain and return all queued lifecycle events.
    ///
    /// The internal queue is bounded at 4096 entries; the oldest entry is
    /// dropped when the queue is full. Call this periodically to avoid
    /// missing events under sustained load.
    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent> {
        self.state.lifecycle_queue.drain(..).collect()
    }

    /// Return a snapshot of cumulative connection statistics.
    pub fn stats(&self) -> TlsDistConnectionStats {
        let base = self.state.stats();
        TlsDistConnectionStats {
            bytes_sent: base.bytes_sent,
            bytes_received: base.bytes_received,
            messages_sent: base.messages_sent,
            messages_received: base.messages_received,
            ticks_sent: base.ticks_sent,
            ticks_received: base.ticks_received,
            last_event_at: base.last_event_at,
            connected_at: base.connected_at,
            current_pending_write_bytes: base.current_pending_write_bytes,
            negotiated_flags: base.negotiated_flags,
            atom_cache: base.atom_cache,
            tls_version: self.tls_version,
            cipher_suite: self.cipher_suite,
        }
    }

    // -----------------------------------------------------------------------
    // Public API
    // -----------------------------------------------------------------------

    /// Encode `msg` and queue the resulting bytes for transmission.
    ///
    /// Attempts a best-effort flush immediately. Bytes that the OS / TLS
    /// record layer does not accept stay queued for the next `poll` call.
    ///
    /// Returns `Err(WriteBufferFull)` if the total queued bytes would exceed
    /// `TickConfig::max_pending_writes_bytes` after appending the encoded message.
    pub fn send(&mut self, msg: DistMessage) -> Result<(), TlsDistBlockingError> {
        let stream = self.stream.as_mut().ok_or(TlsDistBlockingError::Closed)?;
        rizer_erldist_blocking::driver::send(&mut self.state, stream, msg).map_err(Into::into)
    }

    /// Block until `msg` is fully written to the socket or `deadline` passes.
    ///
    /// Encodes the message once, queues it, then loops flushing until the
    /// write buffer drains or the deadline is reached. Returns
    /// `Err(Timeout { stage: Write })` if the deadline expires before the
    /// buffer drains.
    pub fn send_blocking(
        &mut self,
        msg: DistMessage,
        deadline: Instant,
    ) -> Result<(), TlsDistBlockingError> {
        let stream = self.stream.as_mut().ok_or(TlsDistBlockingError::Closed)?;
        rizer_erldist_blocking::driver::send_blocking(&mut self.state, stream, msg, deadline)
            .map_err(Into::into)
    }

    /// Send a minimal health-check probe to the peer's `rex` server and
    /// wait for a reply.
    ///
    /// Sends a `{$gen_call, {FromPid, Tag}, {call, erlang, node, [], none}}`
    /// `RegSend` to `rex` and waits for the first `DistEvent::Message` reply
    /// within `timeout`.
    ///
    /// Returns the elapsed round-trip time on success.
    pub fn health_check(&mut self, timeout: Duration) -> Result<Duration, TlsDistBlockingError> {
        let stream = self.stream.as_mut().ok_or(TlsDistBlockingError::Closed)?;
        rizer_erldist_blocking::driver::health_check(&mut self.state, stream, timeout)
            .map_err(Into::into)
    }

    /// Drive the connection for up to `timeout`.
    ///
    /// In one call:
    /// 1. Returns any buffered events immediately.
    /// 2. Checks the dead-peer deadline (`now - last_read_at > net_ticktime`).
    /// 3. Flushes the write buffer opportunistically.
    /// 4. Sends a tick frame if the tick interval has elapsed.
    /// 5. Reads available bytes from the TLS stream.
    /// 6. Feeds read bytes through `Connection::feed_bytes`.
    /// 7. Loops until `timeout` elapses or at least one event is ready.
    ///
    /// Returns `Ok(Vec<DistEvent>)`, possibly empty if `timeout` elapsed
    /// without inbound data. Returns `Err(PeerNotResponding)` if the
    /// dead-peer deadline fires.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, TlsDistBlockingError> {
        let stream = self.stream.as_mut().ok_or(TlsDistBlockingError::Closed)?;
        rizer_erldist_blocking::driver::poll(&mut self.state, stream, timeout).map_err(Into::into)
    }

    /// Flush pending writes and close the TLS connection gracefully.
    ///
    /// Best-effort: tries to flush queued writes before sending a TLS
    /// `close_notify` and half-closing the TCP write side.
    /// Returns `Err` if the flush or shutdown errors.
    ///
    /// The `Drop` impl calls this and ignores the result.
    pub fn close(mut self) -> Result<(), TlsDistBlockingError> {
        self.close_in_place()
    }

    /// Internal close that works on `&mut self` so `Drop` can call it.
    fn close_in_place(&mut self) -> Result<(), TlsDistBlockingError> {
        let mut stream = match self.stream.take() {
            Some(s) => s,
            None => return Ok(()), // already closed (double-drop or after close())
        };
        rizer_erldist_blocking::driver::close(&mut self.state, &mut stream).map_err(Into::into)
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
// I/O helpers (still used by handshake.rs via pub(crate) import)
// ---------------------------------------------------------------------------

/// Return `true` for OS-level timeout errors.
pub(crate) fn is_timeout_error(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}
