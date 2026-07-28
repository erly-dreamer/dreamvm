//! Internal connection abstraction: a homogeneous plaintext or TLS dist peer.
//!
//! `PeerConn` lets [`crate::node::Node`] hold either a
//! [`erly_erldist_blocking::DistConnection`] or a
//! [`erly_erldist_tls_blocking::TlsDistConnection`] in the same
//! [`crate::peers::PeerEntry`] without making `Node` / `NodePeerHandle` /
//! the `start_<family>_blocking` constructors generic.
//!
//! ## Homogeneity invariant
//!
//! Every peer in a given node uses the same variant. The bind path
//! (`Node::start` / `Node::start_tls`) is the sole producer: it sets
//! `NodeListener` to either `Epmd` / `NoEpmd` (plaintext) or `Tls`, and
//! all inbound connections from that listener are wrapped in the matching
//! `PeerConn` variant. Mixed-variant peers cannot occur by construction.
//! Outbound connections also follow the node's transport (TLS nodes call
//! `erly_erldist_tls_blocking::connect_at`; plaintext nodes call the
//! plaintext `connect_at`). The enum is a naming convenience, not a
//! mixed-protocol multiplexer.

use std::fmt;
use std::time::Duration;

use erly_erldist::{Adapter, DFlags, DistEvent, DistMessage, PeerInfo};
use erly_erldist_blocking::{DistBlockingError, DistConnection, PipeWaker};
use erly_erldist_tls_blocking::{TlsDistBlockingError, TlsDistConnection};

// ---------------------------------------------------------------------------
// PeerConnError
// ---------------------------------------------------------------------------

/// Error type for a [`Node`](crate::Node) connection, covering both plaintext
/// and TLS dist peers.
///
/// Used as the [`erly_erldist::Adapter::Error`] type on [`NodePeerHandle`].
/// Keeps the typed inner errors intact rather than stringifying them, so
/// callers can downcast via [`Error::source`](std::error::Error::source) to
/// recover the underlying plaintext or TLS error.
/// `is_peer_not_responding()` bridges the variant-specific sentinel so callers
/// do not need to pattern-match twice.
///
/// [`NodePeerHandle`]: crate::NodePeerHandle
#[derive(Debug)]
pub enum PeerConnError {
    /// Error from a plaintext [`DistConnection`].
    Plain(DistBlockingError),
    /// Error from a TLS [`TlsDistConnection`].
    Tls(TlsDistBlockingError),
}

impl PeerConnError {
    /// `true` if the error signals that the peer has not responded within
    /// the configured net_ticktime (equivalent to the `PeerNotResponding`
    /// sentinel on both inner error types).
    pub fn is_peer_not_responding(&self) -> bool {
        matches!(
            self,
            Self::Plain(DistBlockingError::PeerNotResponding)
                | Self::Tls(TlsDistBlockingError::PeerNotResponding)
        )
    }
}

impl fmt::Display for PeerConnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plain(e) => write!(f, "{e}"),
            Self::Tls(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PeerConnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Plain(e) => Some(e),
            Self::Tls(e) => Some(e),
        }
    }
}

// `DistBlockingError` and `TlsDistBlockingError` are both `Send + Sync`, so
// `PeerConnError` auto-derives `Send + Sync` (no unsafe impl needed). The
// `Adapter` trait's `Error: Send + Sync + 'static` bound is satisfied.

// ---------------------------------------------------------------------------
// PeerConn
// ---------------------------------------------------------------------------

/// A connected dist peer, either plaintext or TLS.
///
/// `Tls` boxes the `TlsDistConnection` because it is substantially larger
/// than `DistConnection` (clippy `large_enum_variant`); boxing keeps the
/// per-`PeerEntry` allocation size uniform regardless of transport.
///
/// See the module-level homogeneity invariant: only one variant is ever
/// active for a given node; this enum is not a mixed-protocol multiplexer.
/// Both variants are boxed: `DistConnection` (~480 bytes) and
/// `TlsDistConnection` (~1672 bytes) would produce a large enum without
/// indirection; boxing reduces the per-`PeerEntry` stack footprint to one
/// pointer per variant.
pub(crate) enum PeerConn {
    /// Plaintext TCP dist connection.
    Plain(Box<DistConnection>),
    /// TLS dist connection.
    Tls(Box<TlsDistConnection>),
}

impl PeerConn {
    /// Wrap a `DistConnection` in the `Plain` variant.
    pub(crate) fn from_plain(c: DistConnection) -> Self {
        Self::Plain(Box::new(c))
    }

    /// Wrap a `TlsDistConnection` in the `Tls` variant.
    pub(crate) fn from_tls(c: TlsDistConnection) -> Self {
        Self::Tls(Box::new(c))
    }

    /// The validated identity of the remote peer.
    pub(crate) fn peer(&self) -> &PeerInfo {
        match self {
            Self::Plain(c) => c.peer(),
            Self::Tls(c) => c.peer(),
        }
    }

    /// The capability flags negotiated during the dist handshake.
    pub(crate) fn negotiated_flags(&self) -> DFlags {
        match self {
            Self::Plain(c) => c.negotiated_flags(),
            Self::Tls(c) => c.negotiated_flags(),
        }
    }
}

impl Adapter for PeerConn {
    type Error = PeerConnError;
    type Waker = PipeWaker;

    fn waker(&self) -> PipeWaker {
        match self {
            Self::Plain(c) => c.waker(),
            Self::Tls(c) => c.waker(),
        }
    }

    fn negotiated_flags(&self) -> DFlags {
        PeerConn::negotiated_flags(self)
    }

    fn send(&mut self, msg: DistMessage) -> Result<(), PeerConnError> {
        match self {
            Self::Plain(c) => c.send(msg).map_err(PeerConnError::Plain),
            Self::Tls(c) => c.send(msg).map_err(PeerConnError::Tls),
        }
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, PeerConnError> {
        match self {
            Self::Plain(c) => c.poll(timeout).map_err(PeerConnError::Plain),
            Self::Tls(c) => c.poll(timeout).map_err(PeerConnError::Tls),
        }
    }
}
