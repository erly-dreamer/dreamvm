use std::sync::Arc;

use erly_symbols::{NodeName, Pid};

use crate::global::GlobalPhase;
use crate::global::GlobalPhaseKind;
use crate::spawn::SpawnRequest;
use crate::system::SystemMessageKind;

pub use erly_node_substrate::{NodeDownCause, PeerDirection, node_down_reason_term};

/// Which caller-supplied handler callback panicked.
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
        /// The typed handshake failure, preserved as a source-chainable error
        /// (mirrors the tokio sibling and `NodeDownCause::Error`; never a
        /// stringified copy). Downcasts directly to the transport error that
        /// failed the handshake -- `erly_erldist_blocking::DistBlockingError`
        /// on the plaintext listener,
        /// `erly_erldist_tls_blocking::TlsDistBlockingError` on the TLS one.
        /// The one node-internal refusal, the simultaneous-connect tiebreak,
        /// has no underlying transport error and carries a synthesised
        /// `std::io::Error` instead.
        error: Arc<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// An inbound `SPAWN_REQUEST` arrived from a peer (e.g. an `erpc:call`).
    ///
    /// The node stashed a reply slot keyed by `request.ref_`; the caller must
    /// reply -- accept or refuse -- via
    /// [`Node::reply_spawn_request`](crate::Node::reply_spawn_request) (with
    /// `&mut Node`, from the drive loop), or the requesting peer's spawn monitor
    /// stays pending. Bridges to `SubstrateEvent::SpawnRequest` for
    /// substrate-generic hosts: every inbound request surfaces here; there is
    /// no synchronous spawn-handler callback.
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
    /// A caller-supplied handler callback panicked. The drive loop caught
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
    /// surfaces the request to the caller so it can update its own process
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
