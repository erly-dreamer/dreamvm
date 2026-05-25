use std::sync::Arc;

use rizer_symbols::{NodeName, Pid, Ref};

/// Direction of a dist connection.
#[derive(Clone, Copy)]
pub enum PeerDirection {
    /// Peer dialled us.
    Inbound,
    /// We dialled the peer.
    Outbound,
}

/// Why a peer node disconnected.
#[derive(Debug, Clone)]
pub enum NodeDownReason {
    /// Clean TCP close.
    Closed,
    /// Peer stopped responding to ticks.
    PeerNotResponding,
    /// Tick timeout expired.
    TickTimeout,
    /// I/O or protocol error.
    Error(Arc<dyn std::error::Error + Send + Sync + 'static>),
}

impl From<rizer_erldist::NodeDownReason> for NodeDownReason {
    fn from(reason: rizer_erldist::NodeDownReason) -> Self {
        use rizer_erldist::NodeDownReason as Wire;
        match reason {
            Wire::ConnectionClosed => NodeDownReason::Closed,
            Wire::NetTickTimeout => NodeDownReason::TickTimeout,
            Wire::SendNetTickFailed => {
                #[derive(Debug)]
                struct SendNetTickFailed;
                impl std::fmt::Display for SendNetTickFailed {
                    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("send_net_tick_failed")
                    }
                }
                impl std::error::Error for SendNetTickFailed {}
                NodeDownReason::Error(Arc::new(SendNetTickFailed))
            }
            Wire::ConnectionSetupFailed => NodeDownReason::Closed,
        }
    }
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
        reason: NodeDownReason,
    },
    /// An inbound handshake failed.
    ///
    /// Mode B/C only; at v0.1 (Mode A) this event does not fire.
    InboundHandshakeFailed {
        /// Peer name if known at handshake-failure time.
        peer: Option<NodeName>,
        /// Description of the failure.
        error: String,
    },
    /// A `SPAWN_REQUEST` arrived from a remote peer.
    ///
    /// Mode B/C only; at v0.1 (Mode A) this event does not fire.
    SpawnRequested {
        /// The requesting process.
        from: Pid,
        /// The request reference.
        ref_: Ref,
    },
}
