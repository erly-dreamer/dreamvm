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
#[derive(Clone, Debug)]
pub enum GlobalPhase {
    /// Initial contact from a peer running `global:sync`.
    InitConnect {
        /// The peer's version tag term.
        version_tag: Term,
    },
    /// Peer has set the global lock.
    ///
    /// Wire: `{lock_is_set, Node, MyTag, LockId}` (global.erl:1192).
    LockIsSet {
        /// The sending node (position 1 in the wire tuple).
        node: Term,
        /// The lock identifier term (position 3 in the wire tuple).
        lock_id: Term,
        /// Our tag as supplied by the peer (position 2 in the wire tuple).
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
    ///
    /// Wire: `{resolved, Node, HisResolved, HisKnown, _Unused, Names_ext, MyTag}`
    /// (global.erl:1256).
    Resolved {
        /// The sending node (position 1 in the wire tuple).
        node: Term,
        /// Names the peer has resolved (position 2).
        his_resolved: Term,
        /// Names the peer knows about (position 3).
        his_known: Term,
        /// Extended names list (position 5; position 4 is `_Unused`).
        names_ext: Vec<Term>,
        /// Our tag as supplied by the peer (position 6).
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
