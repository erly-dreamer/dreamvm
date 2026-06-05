//! Consumer-facing node lifecycle event vocabulary shared by every
//! [`NodeSubstrate`](crate::NodeSubstrate) implementor.
//!
//! [`PeerDirection`] and [`NodeDownCause`] surface in the
//! substrate-specific `NodeEvent` enum emitted by `erly-node-blocking::Node` and
//! `erly-node-tokio::Node`; [`node_down_reason_term`] is the canonical lowering
//! every host crate uses when re-surfacing a [`NodeDownCause`] inside a
//! [`SubstrateEvent::NodeDown`](crate::SubstrateEvent::NodeDown) (whose `reason`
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
/// Consumer-facing node-level disconnect reason.
///
/// Distinct from `erly_erldist::NodeDownReason` (the wire-level enum whose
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

impl From<erly_erldist::NodeDownReason> for NodeDownCause {
    /// Map the wire-level (`erly-erldist`) disconnect reason onto the
    /// consumer-facing event reason, preserving OTP's `nodedown_reason`
    /// fidelity (ADR 0026) at the node boundary rather than coarsening every
    /// disconnect to `Closed`.
    fn from(reason: erly_erldist::NodeDownReason) -> Self {
        use erly_erldist::NodeDownReason as Wire;
        match reason {
            Wire::ConnectionClosed => NodeDownCause::Closed,
            Wire::NetTickTimeout => NodeDownCause::TickTimeout,
            // The typed transport error rides on the variant payload; thread
            // it through directly rather than fabricating a stub.
            Wire::SendNetTickFailed { source } => NodeDownCause::Error(source),
        }
    }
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
/// [`SubstrateEvent::NodeDown`](crate::SubstrateEvent::NodeDown) (whose
/// `reason` field is a `Term`) call this to produce the canonical OTP atom.
/// The function is the single canonical home for the lowering -- prior to
/// consolidation, every host crate had its own copy.
pub fn node_down_reason_term(reason: &NodeDownCause) -> Term {
    let name = match reason {
        NodeDownCause::Closed => "connection_closed",
        NodeDownCause::TickTimeout | NodeDownCause::PeerNotResponding => "net_tick_timeout",
        NodeDownCause::Error(_) => "send_net_tick_failed",
    };
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("static nodedown_reason atom"))
}

#[cfg(test)]
mod node_down_reason_tests {
    use super::NodeDownCause;

    #[test]
    fn maps_wire_reason_faithfully() {
        use erly_erldist::NodeDownReason as Wire;
        assert!(matches!(
            NodeDownCause::from(Wire::ConnectionClosed),
            NodeDownCause::Closed
        ));
        assert!(matches!(
            NodeDownCause::from(Wire::NetTickTimeout),
            NodeDownCause::TickTimeout
        ));
        // SendNetTickFailed threads the typed source through; verify that the
        // variant maps to NodeDownCause::Error and the source string is preserved.
        let r = NodeDownCause::from(Wire::send_net_tick_failed_for_test("tick write failure"));
        if let NodeDownCause::Error(arc) = r {
            assert_eq!(arc.to_string(), "tick write failure");
        } else {
            panic!("expected NodeDownCause::Error for SendNetTickFailed");
        }
    }
}
