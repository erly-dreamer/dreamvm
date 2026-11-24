//! Caller-facing node lifecycle event vocabulary shared by every
//! [`NodeSubstrate`](crate::substrate::NodeSubstrate) implementor.
//!
//! [`PeerDirection`] and [`NodeDownCause`] surface in the
//! substrate-specific `NodeEvent` enum emitted by `erly-node-blocking::Node` and
//! `erly-node-tokio::Node`; [`node_down_reason_term`] is the canonical lowering
//! every host crate uses when re-surfacing a [`NodeDownCause`] inside a
//! [`SubstrateEvent::NodeDown`](crate::substrate::SubstrateEvent::NodeDown) (whose `reason`
//! field is a substrate-neutral [`Term`]).

use std::sync::Arc;

use erly_etf::Term;
use erly_symbols::Atom;

/// Direction of a dist connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerDirection {
    /// Peer dialled us.
    Inbound,
    /// We dialled the peer.
    Outbound,
}

/// Why a peer node disconnected.
///
/// Caller-facing node-level disconnect reason.
///
/// Distinct from `erly_dist::NodeDownReason` (the wire-level enum whose
/// variant names mirror OTP's `nodedown_reason` atom vocabulary). The wire
/// type maps onto this type at the node boundary via `From`.
#[derive(Debug, Clone)]
pub enum NodeDownCause {
    /// Clean TCP close.
    Closed,
    /// Peer stopped responding to ticks.
    PeerNotResponding,
    /// Tick timeout expired.
    TickTimeout,
    /// I/O or protocol error. The typed source is preserved so callers can
    /// downcast via [`std::error::Error::source`] rather than reading a
    /// stringified summary. `Arc` is used for `Clone` compatibility.
    Error(Arc<dyn std::error::Error + Send + Sync + 'static>),
}

/// Lower a typed [`NodeDownCause`] to its OTP `nodedown_reason` atom term.
///
/// The mapping mirrors OTP's `net_kernel:nodedown_reason/0`:
/// - [`NodeDownCause::Closed`] -> `connection_closed`
/// - [`NodeDownCause::TickTimeout`] / [`NodeDownCause::PeerNotResponding`]
///   -> `net_tick_timeout`
/// - [`NodeDownCause::Error`] -> `send_net_tick_failed`
///
/// Host crates that re-surface a [`NodeDownCause`] inside a
/// [`SubstrateEvent::NodeDown`](crate::substrate::SubstrateEvent::NodeDown) (whose
/// `reason` field is a `Term`) call this to produce the canonical OTP
/// atom.
pub fn node_down_reason_term(reason: &NodeDownCause) -> Term {
    let name = match reason {
        NodeDownCause::Closed => "connection_closed",
        NodeDownCause::TickTimeout | NodeDownCause::PeerNotResponding => "net_tick_timeout",
        NodeDownCause::Error(_) => "send_net_tick_failed",
    };
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("static nodedown_reason atom"))
}

