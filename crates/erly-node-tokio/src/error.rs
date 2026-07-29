use erly_symbols::{Atom, NodeName, Pid};
use thiserror::Error;

/// Errors returned by [`crate::Node`] operations.
#[derive(Debug, Error)]
pub enum NodeError {
    /// Listener startup failed.
    #[error("listener startup failed on {addr}: {source}")]
    BindFailed {
        /// Address that was attempted.
        addr: std::net::SocketAddr,
        /// Underlying listener error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

    /// A `NodeConfig` field violated an invariant.
    #[error("invalid config: {reason}")]
    InvalidConfig {
        /// Human-readable description of the violation.
        reason: String,
    },

    /// Pid is valid but belongs to a remote node.
    #[error("pid is not local: {pid:?}")]
    PidNotLocal {
        /// The foreign pid.
        pid: Pid,
    },

    /// A second `subscribe` was attempted for a pid that already has a live
    /// mailbox slot. OTP: a process's mailbox lives once, from spawn to death;
    /// re-subscribing an already-subscribed pid would orphan the prior handle.
    #[error("pid is already subscribed: {pid:?}")]
    AlreadySubscribed {
        /// The pid that already holds an active mailbox subscription.
        pid: Pid,
    },

    /// Attempted to `register_name` with `undefined` as the name. OTP
    /// `erlang:register/2` rejects this atom specifically
    /// (`register.c::erts_register_name`); `undefined` is OTP's "no name"
    /// sentinel, returned by `whereis/1` to signal absence.
    #[error("'undefined' is not a valid registered name")]
    InvalidName,

    /// Attempted to register a name that is already taken.
    #[error("name already registered: {name} -> {current:?}")]
    NameAlreadyRegistered {
        /// The contested name.
        name: Atom,
        /// The pid currently holding the name.
        current: Pid,
    },

    /// Attempted to unregister a name that is not registered.
    #[error("name not registered: {name}")]
    NameNotRegistered {
        /// The absent name.
        name: Atom,
    },

    /// Attempted to `register_name` a pid that is not alive (no subscribed
    /// mailbox). OTP `erlang:register/2` rejects this with `badarg`
    /// (`bif.c` `BIF_RETTYPE register_2`).
    #[error("pid not alive: {pid:?}")]
    ProcessNotAlive {
        /// The dead-or-never-subscribed pid.
        pid: Pid,
    },

    /// Attempted to `register_name` a pid that already holds a name. OTP
    /// `erlang:register/2` rejects this with `badarg`: a pid may hold at
    /// most one registered name.
    #[error("pid already registered as {existing}: {pid:?}")]
    PidAlreadyRegistered {
        /// The pid that already holds a name.
        pid: Pid,
        /// The existing name the pid is registered under.
        existing: Atom,
    },

    /// Operation requires a connected peer that is not present.
    #[error("peer not connected: {node}")]
    PeerNotConnected {
        /// The absent peer.
        node: NodeName,
    },

    /// The bounded outbound queue for a connected peer is full.
    ///
    /// `NodeSubstrate` operations cannot wait, so callers should yield until
    /// the peer drive task drains capacity and then retry the operation.
    #[error("outbound queue for {node} is full (capacity {capacity})")]
    OutboundQueueFull {
        /// The congested peer.
        node: NodeName,
        /// Configured message capacity of the peer queue.
        capacity: usize,
    },

    /// A reply envelope carried a pid whose node atom is not a valid node name.
    #[error("invalid reply peer node atom {node_atom:?} in pid {pid:?}")]
    InvalidReplyPeerNode {
        /// The pid whose node atom could not be parsed.
        pid: Pid,
        /// The invalid node atom text.
        node_atom: String,
    },

    /// Outbound connection attempt failed.
    #[error("connect failed to {node}: {source}")]
    ConnectFailed {
        /// The target peer.
        node: NodeName,
        /// The underlying dist-connection error. Preserved as a typed,
        /// downcastable source (e.g. to `erly_erldist_tokio::DistTokioError`)
        /// rather than stringified, so a caller can distinguish
        /// peer-not-registered / auth-failed / timeout / version-too-old and
        /// drive retry-vs-give-up logic. Mirrors `BindFailed`'s boxed source.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

    /// A `request_apply` (VM-apply trampoline) was attempted. The tokio node is
    /// a Rust-side BEAM participant with no local VM; it cannot evaluate
    /// arbitrary loaded bytecode (`io_lib:get_until` / `erl_scan:tokens`). The
    /// native file device's `get_until` path is VM-backed only (DREAM); a
    /// tokio-node file host is never driven with a `get_until` request.
    #[error("request_apply requires a BEAM VM; the tokio node hosts none")]
    ApplyUnsupported,
}
