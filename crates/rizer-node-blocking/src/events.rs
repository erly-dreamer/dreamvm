use std::sync::Arc;

use rizer_symbols::{NodeName, Pid, Ref};

use crate::global::GlobalPhase;
use crate::global::GlobalPhaseKind;
use crate::spawn::{SpawnMfa, SpawnOpts};
use crate::system::SystemMessageKind;

/// Direction of a dist connection.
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
    /// I/O or protocol error. The typed source is preserved so callers can
    /// downcast via [`std::error::Error::source`] rather than reading a
    /// stringified summary. `Arc` is used for `Clone` compatibility.
    Error(Arc<dyn std::error::Error + Send + Sync + 'static>),
}

impl From<rizer_erldist::NodeDownReason> for NodeDownReason {
    /// Map the wire-level (`rizer-erldist`) disconnect reason onto the
    /// consumer-facing event reason, preserving OTP's `nodedown_reason`
    /// fidelity (ADR 0026) at the `rizer-node-blocking-blocking` boundary rather than
    /// coarsening every disconnect to `Closed`.
    fn from(reason: rizer_erldist::NodeDownReason) -> Self {
        use rizer_erldist::NodeDownReason as Wire;
        match reason {
            Wire::ConnectionClosed => NodeDownReason::Closed,
            Wire::NetTickTimeout => NodeDownReason::TickTimeout,
            // SendNetTickFailed is a transport-write failure. Wrap the OTP
            // reason name as a static string error so the Arc<dyn Error>
            // source chain carries the cause without losing the typed shape.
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
            // ConnectionSetupFailed: no current rizer emit site; forward-compat
            // for consumers mapping the full OTP nodedown_reason vocabulary.
            // Treat as a generic connection close at the rizer-node-blocking boundary.
            Wire::ConnectionSetupFailed => NodeDownReason::Closed,
        }
    }
}

/// Which consumer-supplied handler callback panicked.
pub enum HandlerKind {
    /// The `SpawnHandler`.
    Spawn,
    /// The `SystemMessageHandler`.
    SystemMessage,
    /// The `GlobalHandler`.
    Global,
}

/// Context carried by `NodeEvent::HandlerPanicked`.
pub enum HandlerContext {
    /// `SpawnHandler::handle` panicked on a `SPAWN_REQUEST` from `from`.
    Spawn {
        /// The requesting process.
        from: Pid,
        /// The request reference.
        ref_: Ref,
        /// The requested MFA.
        mfa: SpawnMfa,
    },
    /// `SystemMessageHandler::handle` panicked dispatching a `sys` message.
    SystemMessage {
        /// The originating process.
        from_pid: Pid,
        /// The classified message kind (payload omitted to keep the event cheap).
        message_kind: SystemMessageKind,
    },
    /// `GlobalHandler::handle` panicked dispatching a `global` phase.
    Global {
        /// The peer that triggered the phase.
        peer: NodeName,
        /// The classified phase kind.
        phase_kind: GlobalPhaseKind,
    },
}

/// A net_kernel query from a peer.
pub enum NetKernelQueryKind {
    /// `net_kernel:nodes/0` equivalent.
    Nodes,
    /// `net_kernel:monitor_nodes/1,2`.
    MonitorNodes {
        /// Whether to enable or disable monitoring.
        enabled: bool,
        /// Options term.
        options: rizer_etf::Term,
    },
    /// Status query.
    GetStatus,
    /// Any net_kernel message shape not recognised by rizer-node-blocking.
    Other(rizer_etf::Term),
}

/// An event emitted by `Node::poll`.
pub enum NodeEvent {
    /// A new peer dist connection was established.
    PeerConnected {
        /// The peer's node name.
        node: NodeName,
        /// Whether the connection was inbound or outbound.
        direction: PeerDirection,
    },
    /// A peer dist connection was lost.
    PeerDisconnected {
        /// The peer's node name.
        node: NodeName,
        /// Why it disconnected.
        reason: NodeDownReason,
    },
    /// An inbound dist handshake failed before the peer identity was established.
    InboundHandshakeFailed {
        /// The peer's name, if it was known before the failure.
        peer: Option<NodeName>,
        /// Description of the failure.
        error: String,
    },
    /// An inbound `SPAWN_REQUEST` arrived and no `SpawnHandler` is installed,
    /// or the handler returned `SpawnDecision::Reply`.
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
    /// A `SpawnHandler` returned `SpawnDecision::Defer`. The consumer now owns
    /// the reply and must call `NodeReplyHandle::reply_spawn_request`.
    SpawnRequestDeferred {
        /// The requesting process.
        from: Pid,
        /// The request reference.
        ref_: Ref,
        /// Debug fingerprint for log correlation.
        fingerprint: String,
    },
    /// A `net_kernel` query arrived from a peer.
    NetKernelQuery {
        /// The querying peer.
        from: NodeName,
        /// The classified query.
        query: NetKernelQueryKind,
    },
    /// A `global` protocol message arrived from a peer.
    GlobalProtocol {
        /// The phase of the global handshake.
        phase: Box<GlobalPhase>,
        /// The peer that sent it.
        from: NodeName,
    },
    /// A `Backpressure` mailbox crossed its `high_water`; reads are paused.
    MailboxBackpressureEngaged {
        /// The peer whose connection is paused.
        peer: NodeName,
        /// The mailbox that tripped `high_water`.
        high_water_mailbox: Pid,
    },
    /// The same connection drained below `low_water`; reads resumed.
    MailboxBackpressureReleased {
        /// The peer whose connection resumed.
        peer: NodeName,
    },
    /// A `KillSubscription` policy fired: the subscription for `pid` was
    /// terminated.
    SubscriptionKilled {
        /// The terminated pid.
        pid: Pid,
        /// The configured exit reason.
        reason: rizer_etf::Term,
    },
    /// A consumer-supplied handler callback panicked. The drive loop caught
    /// the panic and applied the documented default-refuse behaviour.
    HandlerPanicked {
        /// Which handler panicked.
        kind: HandlerKind,
        /// What it was dispatching when it panicked.
        context: HandlerContext,
        /// The panic payload as a string.
        payload: String,
    },
    /// An inbound `GROUP_LEADER` (DOP op 7) message arrived from a peer.
    ///
    /// `erlang:group_leader/2` across node boundaries generates this op. rizer-node-blocking
    /// does not maintain per-process group_leader state internally; this event
    /// surfaces the request to the consumer so it can update its own process
    /// state as needed.
    ///
    /// OTP encode side: `dist.c:1831-1838` (`erts_dsig_send_group_leader`).
    /// OTP decode / signal delivery: `dist.c:2871-2882` (`DOP_GROUP_LEADER`
    /// handler; `tuple[2]` = new group leader, `tuple[3]` = updated process).
    IncomingGroupLeader {
        /// The new group leader pid (wire position 1 / `tuple[2]` at
        /// `dist.c:2877`).
        from: Pid,
        /// The process whose group leader is being updated (wire position 2 /
        /// `tuple[3]` at `dist.c:2878`).
        to: Pid,
    },
}

#[cfg(test)]
mod node_down_reason_tests {
    use super::NodeDownReason;

    #[test]
    fn maps_wire_reason_faithfully() {
        use rizer_erldist::NodeDownReason as Wire;
        assert!(matches!(
            NodeDownReason::from(Wire::ConnectionClosed),
            NodeDownReason::Closed
        ));
        assert!(matches!(
            NodeDownReason::from(Wire::NetTickTimeout),
            NodeDownReason::TickTimeout
        ));
        let r = NodeDownReason::from(Wire::SendNetTickFailed);
        if let NodeDownReason::Error(arc) = r {
            assert_eq!(arc.to_string(), "send_net_tick_failed");
        } else {
            panic!("expected NodeDownReason::Error for SendNetTickFailed");
        }
    }
}
