use std::fmt;
use std::time::Instant;

use crate::{AtomCacheStats, DFlags, NodeDownReason};
use erly_symbols::NodeName;

/// Lifecycle events emitted by a [`crate::blocking::DistConnection`].
///
/// Retrieved via [`crate::blocking::DistConnection::lifecycle_events`]. The queue is bounded
/// at 4096 entries; oldest entries are dropped when the queue is full.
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
    /// The peer closed the connection cleanly (sent TCP FIN).
    ///
    /// Carries a [`NodeDownReason`]: post-handshake close reasons use OTP's
    /// `nodedown_reason` value rather than the handshake-phase `CloseReason`.
    /// The normal value is [`NodeDownReason::ConnectionClosed`].
    PeerClosed {
        /// The OTP `nodedown_reason` value describing the close.
        reason: NodeDownReason,
    },
    /// The connection has been closed.
    Closed,
}

/// Cumulative statistics for a [`crate::blocking::DistConnection`].
///
/// Retrieved via [`crate::blocking::DistConnection::stats`].
#[derive(Debug, Clone)]
pub struct DistConnectionStats {
    /// Total encoded distribution-message bytes admitted to the write buffer,
    /// excluding tick frames. Counted when a message is queued, before the
    /// transport flush that delivers it.
    pub bytes_sent: u64,
    /// Total bytes read from the peer.
    pub bytes_received: u64,
    /// Total distribution messages admitted to the write buffer (counted on
    /// queueing, like `bytes_sent`).
    pub messages_sent: u64,
    /// Total distribution messages received (non-tick, non-closed, non-badframe).
    pub messages_received: u64,
    /// Total tick frames flushed out of the write buffer.
    pub ticks_sent: u64,
    /// Total tick frames received.
    pub ticks_received: u64,
    /// Instant of the last read that decoded at least one inbound event.
    pub last_event_at: Option<Instant>,
    /// Instant the connection was established (handshake completed).
    pub connected_at: Instant,
    /// Current number of bytes queued in the write buffer.
    pub current_pending_write_bytes: usize,
    /// The capability flags negotiated during the handshake.
    pub negotiated_flags: DFlags,
    /// Atom cache statistics, if the connection uses atom caching.
    pub atom_cache: Option<AtomCacheStats>,
}

/// Stage at which a timeout occurred on the distribution connection.
///
/// Distinct from the `TimeoutStage` in `erly_epmd::blocking`, which covers
/// the EPMD protocol stages; this enum covers the distribution-connection
/// stages.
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
    /// Timeout during an acceptor-side handshake write.
    AcceptHandshakeWrite,
    /// Timeout while waiting to accept: either the arrival wait on the
    /// listener socket or an acceptor-side handshake read.
    AcceptHandshakeRead,
    /// Timeout during a health check RPC round trip.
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
            Self::HealthCheck => write!(f, "health_check"),
        }
    }
}
