//! Lifecycle events and statistics for a tokio `DistConnection`.

use std::fmt;
use std::time::Instant;

use crate::{AtomCacheStats, DFlags, NodeDownReason};
use erly_symbols::NodeName;

/// Lifecycle events emitted by a [`crate::tokio::DistConnection`].
///
/// Retrieved via [`crate::tokio::DistConnection::lifecycle_events`].
/// The queue is bounded at 4096 entries.
#[derive(Debug)]
pub enum DistConnectionEvent {
    /// The handshake phase has started.
    HandshakeBegin,
    /// The handshake completed successfully.
    HandshakeComplete {
        /// The remote peer's node name.
        peer: NodeName,
        /// The remote peer's creation counter.
        peer_creation: u32,
    },
    /// A tick frame was sent to the peer.
    TickSent,
    /// A tick frame was received from the peer.
    TickReceived,
    /// Write buffer has exceeded the warning threshold.
    BackpressureWarning {
        /// Current number of bytes in the write buffer.
        pending_bytes: usize,
        /// The threshold that was exceeded.
        threshold: usize,
    },
    /// Write buffer has dropped below the recovery threshold.
    BackpressureRecovered,
    /// No inbound data received within `net_ticktime`; peer may be dead.
    PeerNotResponding,
    /// The peer closed the connection cleanly.
    PeerClosed {
        /// The cause, matching OTP's `nodedown_reason` vocabulary.
        reason: NodeDownReason,
    },
    /// The connection has been closed.
    Closed,
}

/// Cumulative statistics for a [`crate::tokio::DistConnection`].
///
/// Retrieved via [`crate::tokio::DistConnection::stats`].
#[derive(Debug, Clone)]
pub struct DistConnectionStats {
    /// Total bytes sent to the peer.
    pub bytes_sent: u64,
    /// Total bytes received from the peer.
    pub bytes_received: u64,
    /// Total distribution messages sent.
    pub messages_sent: u64,
    /// Total distribution messages received.
    pub messages_received: u64,
    /// Total tick frames sent.
    pub ticks_sent: u64,
    /// Total tick frames received.
    pub ticks_received: u64,
    /// Instant of the last inbound event.
    pub last_event_at: Option<Instant>,
    /// Instant the connection was established.
    pub connected_at: Instant,
    /// Current number of bytes queued in the write buffer.
    pub current_pending_write_bytes: usize,
    /// The capability flags negotiated during the handshake.
    pub negotiated_flags: DFlags,
    /// Atom cache statistics, if the connection uses atom caching.
    pub atom_cache: Option<AtomCacheStats>,
}

/// Stage at which a configured deadline elapsed on the distribution
/// connection or handshake.
///
/// Mirrors `crate::blocking::TimeoutStage` so the blocking and tokio
/// adapters report the same vocabulary. The two enums live in separate
/// crates: `erly-erldist-tokio` has no runtime dep on `erly-erldist-blocking`
/// (it is a sibling, not a wrapper), so the type is defined here and
/// re-exported by the TLS tokio sibling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutStage {
    /// Timeout during TCP connect.
    Connect,
    /// Timeout during a post-handshake socket write.
    Write,
    /// Timeout during a post-handshake socket read.
    Read,
    /// Timeout during an initiator-side handshake write.
    HandshakeWrite,
    /// Timeout during an initiator-side handshake read.
    HandshakeRead,
    /// Timeout during an acceptor-side handshake write.
    AcceptHandshakeWrite,
    /// Timeout during an acceptor-side handshake read.
    AcceptHandshakeRead,
    /// Timeout while awaiting the original inbound cookie source.
    CookieResolution,
    /// Timeout during a health-check RPC round trip.
    HealthCheck,
}

impl fmt::Display for TimeoutStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect => write!(f, "connect"),
            Self::Write => write!(f, "write"),
            Self::Read => write!(f, "read"),
            Self::HandshakeWrite => write!(f, "handshake_write"),
            Self::HandshakeRead => write!(f, "handshake_read"),
            Self::AcceptHandshakeWrite => write!(f, "accept_handshake_write"),
            Self::AcceptHandshakeRead => write!(f, "accept_handshake_read"),
            Self::CookieResolution => write!(f, "accept_cookie_resolution"),
            Self::HealthCheck => write!(f, "health_check"),
        }
    }
}
