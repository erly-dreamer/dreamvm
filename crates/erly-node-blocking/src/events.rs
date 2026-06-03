use std::sync::Arc;

use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use crate::global::GlobalPhase;
use crate::global::GlobalPhaseKind;
use crate::spawn::SpawnRequest;
use crate::system::SystemMessageKind;

/// Direction of a dist connection.
pub enum PeerDirection {
    /// Peer dialled us.
    Inbound,
    /// We dialled the peer.
    Outbound,
}

/// Why a peer node disconnected.
///
/// Consumer-facing node-level disconnect reason. Byte-identical sibling lives
/// in `erly_node_tokio`; if you change one, change the other.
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
    /// fidelity (ADR 0026) at the `erly-node-blocking` boundary rather than
    /// coarsening every disconnect to `Closed`.
    fn from(reason: erly_erldist::NodeDownReason) -> Self {
        use erly_erldist::NodeDownReason as Wire;
        match reason {
            Wire::ConnectionClosed => NodeDownCause::Closed,
            Wire::NetTickTimeout => NodeDownCause::TickTimeout,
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

/// Which consumer-supplied handler callback panicked.
pub enum HandlerKind {
    /// The `SystemMessageHandler`.
    SystemMessage,
    /// The `GlobalHandler`.
    Global,
}

/// Context carried by `NodeEvent::HandlerPanicked`.
pub enum HandlerContext {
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
        options: erly_etf::Term,
    },
    /// `net_kernel:get_state/0` query (bare atom `get_state` inside `'$gen_call'`).
    ///
    /// OTP replies with a map `#{started => ..., name_type => ..., name => ...,
    /// name_domain => ...}` (`net_kernel.erl:1322-1343`).
    GetState,
    /// Any net_kernel message shape not recognised by erly-node-blocking.
    Other(erly_etf::Term),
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
        reason: NodeDownCause,
    },
    /// An inbound dist handshake failed before the peer identity was established.
    InboundHandshakeFailed {
        /// The peer's name, if it was known before the failure.
        peer: Option<NodeName>,
        /// Description of the failure.
        error: String,
    },
    /// An inbound `SPAWN_REQUEST` arrived from a peer (e.g. an `erpc:call`).
    ///
    /// The node stashed a reply slot keyed by `request.ref_`; the consumer MUST
    /// reply -- accept or refuse -- via
    /// [`Node::reply_spawn_request`](crate::Node::reply_spawn_request) (with
    /// `&mut Node`, from the drive loop), or the requesting peer's spawn monitor
    /// stays pending. Bridges to
    /// `SubstrateEvent::SpawnRequest` for substrate-generic hosts (ADR 0034
    /// follow-on): every inbound request surfaces here; there is no synchronous
    /// spawn-handler callback.
    SpawnRequest {
        /// The fully-decoded request; reply by `request.ref_`. Boxed to keep
        /// `NodeEvent` small (the request carries the full arg-list term).
        request: Box<SpawnRequest>,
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
        reason: erly_etf::Term,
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
    /// `erlang:group_leader/2` across node boundaries generates this op. erly-node-blocking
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
        let r = NodeDownCause::from(Wire::SendNetTickFailed);
        if let NodeDownCause::Error(arc) = r {
            assert_eq!(arc.to_string(), "send_net_tick_failed");
        } else {
            panic!("expected NodeDownCause::Error for SendNetTickFailed");
        }
    }
}
