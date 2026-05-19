use rizer_etf::Term;
use rizer_symbols::NodeName;

/// Consumer-supplied handler for `global` protocol phases.
pub trait GlobalHandler: Send + Sync {
    /// Decide how to respond to the given global protocol phase from `from`.
    fn handle(&self, phase: GlobalPhase, from: &NodeName) -> GlobalResponse;
}

/// How to participate in the `global` name-registry protocol.
pub enum GlobalStrategy {
    /// Respond to `init_connect` with immediate `in_sync` claiming zero names.
    /// Silently drop subsequent global protocol messages. The default.
    HonestStub,
    /// Refuse global protocol participation: do not respond to `init_connect`.
    /// Peers will time out and treat us as a non-participant.
    Refuse,
    /// Consumer-supplied handler (advanced; rare).
    Custom(Box<dyn GlobalHandler>),
}

/// A phase of the `global` name-registry handshake.
#[derive(Clone)]
pub enum GlobalPhase {
    /// Initial contact from a peer running `global:sync`.
    InitConnect {
        /// The peer's version tag term.
        version_tag: Term,
    },
    /// Peer has set the global lock.
    LockIsSet {
        /// The lock identifier term.
        lock_id: Term,
        /// Our tag as supplied by the peer.
        my_tag: Term,
    },
    /// Peer is exchanging name lists.
    Exchange {
        /// The peer's name list.
        name_list: Vec<Term>,
        /// The peer's extended name list.
        name_ext_list: Vec<Term>,
        /// Our tag as supplied by the peer.
        my_tag: Term,
    },
    /// Peer has resolved conflicts.
    Resolved {
        /// Names the peer has resolved.
        his_resolved: Term,
        /// Names the peer knows about.
        his_known: Term,
        /// Extended names list.
        names_ext: Vec<Term>,
        /// Our tag as supplied by the peer.
        my_tag: Term,
    },
    /// Peer signals synchronisation complete.
    InSync {
        /// Whether the peer considers us a known node.
        is_known: bool,
    },
}

/// How to respond to a `global` protocol phase.
pub enum GlobalResponse {
    /// Send an `in_sync` cast back claiming zero names (the `HonestStub` default).
    InSync,
    /// Drop the message silently.
    Drop,
    /// Disconnect: this exchange is unrecoverable.
    Disconnect,
}

/// Classifier for [`GlobalPhase`] variants without the embedded terms.
/// Used in `HandlerContext::Global` so the event stays cheap to emit.
#[derive(Clone)]
pub enum GlobalPhaseKind {
    /// Corresponds to [`GlobalPhase::InitConnect`].
    InitConnect,
    /// Corresponds to [`GlobalPhase::LockIsSet`].
    LockIsSet,
    /// Corresponds to [`GlobalPhase::Exchange`].
    Exchange,
    /// Corresponds to [`GlobalPhase::Resolved`].
    Resolved,
    /// Corresponds to [`GlobalPhase::InSync`].
    InSync,
}
