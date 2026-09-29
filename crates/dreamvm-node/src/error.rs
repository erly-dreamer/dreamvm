//! Error types for the per-node coordinator.

use erly_symbols::NodeName;
use thiserror::Error;

/// Errors from [`crate::DreamNode`] operations.
///
/// Transport failures are preserved in [`Self::Transport`]. Other variants add
/// the peer, callback, or configuration context needed to diagnose the failed
/// node operation.
#[derive(Debug, Error)]
pub enum NodeCoordError {
    /// The coordinator failed to start because the node name is invalid.
    #[error("invalid node name '{name}': {reason}")]
    InvalidNodeName {
        /// The node name string that was rejected.
        name: String,
        /// Description of the parse or validation failure.
        reason: String,
    },

    /// A connection to the given peer could not be established.
    #[error("connect to '{peer}' failed: {reason}")]
    ConnectFailed {
        /// The peer node name.
        peer: NodeName,
        /// The underlying error description.
        reason: String,
    },

    /// Attempted to route a message to a peer node for which there is no
    /// active connection.
    ///
    /// Per OTP SEND semantics, outbound sends to dead/unknown peers are
    /// silently dropped at the BEAM level.  This error surfaces for callers
    /// that need to distinguish the case (e.g., RPC initiators).
    #[error("no active connection to peer '{peer}'")]
    NoConnection {
        /// The target peer node name.
        peer: NodeName,
    },

    /// An accept was requested before the node started listening.
    ///
    /// `DreamNode::accept_one` requires a bound listener; call `listen` first.
    #[error("node is not listening; call `listen` before accepting inbound connections")]
    NotListening,

    /// A dynamic-name client was asked to accept inbound connections.
    ///
    /// `DFLAG_NAME_ME` nodes are hidden client identities owned by their naming
    /// connection. They neither listen nor register with EPMD.
    #[error("a dynamic-name node cannot listen for inbound connections")]
    DynamicNodeCannotListen,

    /// A listener replacement was attempted while the old distribution
    /// incarnation still has connected peers.
    #[error(
        "cannot replace the distribution listener while {connected_peers} peer connection(s) \
         still belong to the active incarnation"
    )]
    ListenerRebindWithActivePeers {
        /// Number of peer connections which must be torn down first.
        connected_peers: usize,
    },

    /// A listener replacement was attempted while admission for the old
    /// incarnation was detached into an accept task.
    #[error(
        "cannot replace the distribution listener while an accept task still owns \
         admission for the active incarnation"
    )]
    ListenerRebindWithDetachedAdmission,

    /// A detached inbound acceptor was offered to a coordinator other than
    /// the one which detached it.
    #[error("the inbound acceptor belongs to a different node coordinator")]
    ForeignInboundAcceptor,

    /// A custom `epmd_module` was configured without the callback handle needed
    /// to execute its BEAM callbacks.
    ///
    /// The coordinator invokes `register_node/3` while listening and
    /// `port_please/2` while connecting. Configure the handle with
    /// [`crate::DreamNode::with_native_callback_handle`]. DREAM returns this
    /// error instead of silently falling back to the default EPMD client.
    ///
    /// The default `erl_epmd` module (contact an `epmd` daemon) and DREAM's
    /// additive `ERL_DIST_PORT` bypass never reach this arm.
    ///
    /// `net_kernel:epmd_module/0` resolves the module; `inet_tcp_dist:fam_listen`
    /// calls `EpmdMod:register_node(Name, Port, Family)` and `fam_setup` calls
    /// `EpmdMod:port_please(Name, Ip)`.
    #[error(
        "custom epmd_module '{module}' is configured but the coordinator has no \
         native-callback handle to invoke its '{callback}' callback; configure \
         one with DreamNode::with_native_callback_handle"
    )]
    CustomEpmdModuleUnsupported {
        /// The configured custom module name (e.g. `my_epmd`).
        module: String,
        /// The OTP epmd_module callback DREAM would have invoked at this point
        /// (`register_node/3` at listen, `port_please/2` at connect).
        callback: &'static str,
    },

    /// A custom `epmd_module` BEAM callback was invoked but returned a result
    /// that violates the OTP contract (or raised): `register_node/3` returned
    /// `{error, _}` / did not return `{ok, Creation}`, `port_please/2` did not
    /// return `{port, _, _}` or `noport`, `address_please/3` failed, or
    /// `start_link/0` did not start.
    ///
    /// This is the epmd_module equivalent of an `epmd` daemon refusing a
    /// registration or lookup: the distribution operation cannot proceed, so the
    /// coordinator surfaces it rather than guessing.
    ///
    /// `inet_tcp_dist:fam_listen` aborts its `maybe` chain when
    /// `register_node/3` does not match `{ok, Creation}`; `fam_setup` calls
    /// `?shutdown(Node)` when `port_please/2` is not `{port, _, _}`.
    #[error("custom epmd_module '{module}' callback '{callback}' failed: {reason}")]
    EpmdModuleCallbackFailed {
        /// The configured custom module name (e.g. `my_epmd`).
        module: String,
        /// The OTP epmd_module callback that returned a non-conforming result.
        callback: &'static str,
        /// A rendering of the offending result term (or failure reason).
        reason: String,
    },

    /// The VM identity domain rejected a distribution lifecycle transition.
    #[error("distribution identity lifecycle rejected the operation: {0}")]
    IdentityLifecycle(#[from] dreamvm_term::VmIdentityLifecycleError),

    /// Node-entry retention or controller publication refused storage.
    #[error("node-entry admission rejected the operation: {0}")]
    NodeEntry(#[from] dreamvm_term::IdentityClassificationError),

    /// Peer-pool bookkeeping could not be reserved before publication.
    #[error("peer-pool bookkeeping storage could not be reserved")]
    PeerStorageCapacity,

    /// A pg host was attached to a VM identity or distribution incarnation it
    /// does not belong to, or its task stopped while attachment was being
    /// established.
    #[error("pg host identity/lifecycle rejected the operation: {0}")]
    PgHost(#[from] dreamvm_host_runtime::HostRuntimeError),

    /// A second pg host was attached without first shutting down the original.
    #[error("a pg host is already attached to this node")]
    PgHostAlreadyAttached,

    /// Replacing a listener would advance the distribution incarnation while
    /// the attached pg host still owns pids, mailboxes, and monitor state from
    /// the old incarnation.
    #[error(
        "cannot replace the distribution listener while a pg host is attached; \
         finish distribution shutdown and create a fresh pg host"
    )]
    PgHostRebindRequired,

    /// A distribution transport error propagated up from `DistClient`.
    #[error("distribution transport error: {0}")]
    Transport(#[from] dreamvm_distribution::DistError),
}
