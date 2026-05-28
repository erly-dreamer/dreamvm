use std::sync::Arc;

use erly_symbols::{NodeName, Pid, Ref};

use crate::spawn::{SpawnMfa, SpawnOpts};

/// Direction of a dist connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

impl From<erly_erldist::NodeDownReason> for NodeDownReason {
    fn from(reason: erly_erldist::NodeDownReason) -> Self {
        use erly_erldist::NodeDownReason as Wire;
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
    /// Fired by Mode B/C accept loops.
    InboundHandshakeFailed {
        /// Peer name if known at handshake-failure time.
        peer: Option<NodeName>,
        /// The typed handshake failure, preserved as a source-chainable error
        /// (mirrors `NodeDownReason::Error`; never a stringified copy).
        error: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// An inbound `SPAWN_REQUEST` arrived and no `SpawnHandler` is installed.
    SpawnRequest {
        /// The requesting process.
        from: Pid,
        /// The request reference.
        ref_: Ref,
        /// The requested MFA.
        mfa: SpawnMfa,
        /// The spawn options.
        opts: SpawnOpts,
    },
    /// A `SpawnHandler` returned `SpawnDecision::Defer`.
    SpawnRequestDeferred {
        /// The requesting process.
        from: Pid,
        /// The request reference.
        ref_: Ref,
        /// Debug fingerprint for log correlation.
        fingerprint: String,
    },
}
