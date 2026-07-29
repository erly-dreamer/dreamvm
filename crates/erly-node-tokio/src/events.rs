use std::sync::Arc;

use erly_symbols::{NodeName, Pid};

use crate::spawn::SpawnRequest;

pub use erly_node_substrate::{NodeDownCause, PeerDirection, node_down_reason_term};

/// Caller-facing node lifecycle events.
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
    /// The node stashed a reply slot keyed by `request.ref_`; the caller MUST
    /// reply (accept or refuse) via
    /// [`crate::Node::reply_spawn_request`] (from the drive loop), or the
    /// requesting peer's spawn monitor stays pending. A configured
    /// [`NodeConfig::spawn_defer_timeout`](crate::NodeConfig::spawn_defer_timeout)
    /// auto-refuses an unanswered request instead. Every inbound request
    /// surfaces here; there is no synchronous spawn-handler callback.
    SpawnRequest {
        /// The fully-decoded request; reply by `request.ref_`. Boxed to keep
        /// `NodeEvent` small (the request carries the full arg-list term).
        request: Box<SpawnRequest>,
    },
    /// An inbound `GROUP_LEADER` (DOP op 7) message arrived from a peer.
    ///
    /// `erlang:group_leader/2` across node boundaries generates this op.
    /// erly-node-tokio does not maintain per-process group-leader state
    /// internally; this event surfaces the request to the caller so it can
    /// update its own process state as needed.
    IncomingGroupLeader {
        /// The new group leader pid.
        from: Pid,
        /// The process whose group leader is being updated.
        to: Pid,
    },
}
