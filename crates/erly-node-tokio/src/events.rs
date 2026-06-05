use std::sync::Arc;

use erly_symbols::NodeName;

use crate::spawn::SpawnRequest;

pub use erly_node_substrate::{NodeDownCause, PeerDirection, node_down_reason_term};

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
