use std::sync::Arc;

use erly_etf::Term;
use erly_symbols::{Atom, NodeName};

use crate::spawn::SpawnRequest;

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
/// Consumer-facing node-level disconnect reason. Byte-identical sibling lives
/// in `erly_node_blocking`; if you change one, change the other.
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
    fn from(reason: erly_erldist::NodeDownReason) -> Self {
        use erly_erldist::NodeDownReason as Wire;
        match reason {
            Wire::ConnectionClosed => NodeDownCause::Closed,
            Wire::NetTickTimeout => NodeDownCause::TickTimeout,
            Wire::SendNetTickFailed => {
                #[derive(Debug)]
                struct SendNetTickFailed;
                impl std::fmt::Display for SendNetTickFailed {
                    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("send_net_tick_failed")
                    }
                }
                impl std::error::Error for SendNetTickFailed {}
                NodeDownCause::Error(Arc::new(SendNetTickFailed))
            }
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
/// [`SubstrateEvent::NodeDown`](erly_node_substrate::SubstrateEvent::NodeDown)
/// (whose `reason` field is a `Term`) call this to produce the canonical OTP
/// atom. The function is the single canonical home for the lowering -- prior
/// to consolidation, every host crate had its own copy.
pub fn node_down_reason_term(reason: &NodeDownCause) -> Term {
    let name = match reason {
        NodeDownCause::Closed => "connection_closed",
        NodeDownCause::TickTimeout | NodeDownCause::PeerNotResponding => "net_tick_timeout",
        NodeDownCause::Error(_) => "send_net_tick_failed",
    };
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("static nodedown_reason atom"))
}

/// Consumer-facing node lifecycle events.
pub enum NodeEvent {
    /// A peer successfully connected (inbound or outbound handshake complete).
    PeerConnected {
        /// The peer node name.
        node: NodeName,
        /// Whether we initiated or received the connection.
        direction: PeerDirection,
    },
    /// A peer disconnected.
    PeerDisconnected {
        /// The peer node name.
        node: NodeName,
        /// Why it disconnected.
        reason: NodeDownCause,
    },
    /// An inbound handshake failed.
    ///
    /// Fired by Mode B/C accept loops.
    InboundHandshakeFailed {
        /// Peer name if known at handshake-failure time.
        peer: Option<NodeName>,
        /// The typed handshake failure, preserved as a source-chainable error
        /// (mirrors `NodeDownCause::Error`; never a stringified copy).
        error: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// An inbound `SPAWN_REQUEST` arrived from a peer (e.g. an `erpc:call`).
    ///
    /// The node stashed a reply slot keyed by `request.ref_`; the consumer MUST
    /// reply -- accept or refuse -- via
    /// [`crate::Node::reply_spawn_request`] (from the drive loop), or the
    /// requesting peer's spawn monitor stays pending. Bridges to
    /// `SubstrateEvent::SpawnRequest` for substrate-generic hosts (ADR 0034/0035):
    /// every inbound request surfaces here; there is no synchronous
    /// spawn-handler callback.
    SpawnRequest {
        /// The fully-decoded request; reply by `request.ref_`. Boxed to keep
        /// `NodeEvent` small (the request carries the full arg-list term).
        request: Box<SpawnRequest>,
    },
}
