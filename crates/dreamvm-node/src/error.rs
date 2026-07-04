//! Error types for the per-node coordinator.

use thiserror::Error;

/// Errors from `DreamNode` operations.
///
/// Distinct from `dreamvm_distribution::DistError` (transport layer) and
/// `erly_node_tokio::NodeError` (erly peer-connection layer). This type covers
/// coordinator-level failures: connection lifecycle and outbound routing.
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
        peer: String,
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
        peer: String,
    },

    /// An accept was requested before the node started listening.
    ///
    /// `DreamNode::accept_one` requires a bound listener; call `listen` first.
    #[error("node is not listening; call `listen` before accepting inbound connections")]
    NotListening,

    /// A custom `epmd_module` was configured (`-epmd_module Mod` /
    /// `-kernel epmd_module Mod`) but DREAM's Rust-native distribution does not
    /// yet invoke its BEAM callbacks.
    ///
    /// DREAM's distribution transport (registration + peer port resolution) is
    /// Rust-native: the node coordinator drives EPMD registration and
    /// `port_please` directly rather than running the OTP
    /// `inet_tcp_dist` / `erl_epmd` bytecode. A custom `epmd_module` supplies
    /// `register_node/3` (at listen) and `port_please/2` (at connect); honouring
    /// it means the coordinator *calling those BEAM callbacks* at the same points
    /// OTP's `inet_tcp_dist` does. That callback bridge is not yet wired to the
    /// coordinator, so rather than SILENTLY contacting `epmd` -- the exact
    /// surprise the user asked to avoid by naming a custom module -- the
    /// coordinator fails loud here, naming the callback it would have invoked.
    ///
    /// The default `erl_epmd` module (contact an `epmd` daemon) and DREAM's
    /// additive `ERL_DIST_PORT` bypass are unaffected.
    ///
    /// # OTP citation
    ///
    /// `net_kernel:epmd_module/0` (`lib/kernel/src/net_kernel.erl:2509`) resolves
    /// the module; `inet_tcp_dist.erl` `fam_listen` calls
    /// `EpmdMod:register_node(Name, Port, Family)` and `fam_setup` calls
    /// `EpmdMod:port_please(Name, Ip)`.
    #[error(
        "custom epmd_module '{module}' is configured but DREAM does not yet \
         invoke its '{callback}' callback; only the default erl_epmd and \
         ERL_DIST_PORT are supported"
    )]
    CustomEpmdModuleUnsupported {
        /// The configured custom module name (e.g. `my_epmd`).
        module: String,
        /// The OTP epmd_module callback DREAM would have invoked at this point
        /// (`register_node/3` at listen, `port_please/2` at connect).
        callback: &'static str,
    },

    /// A distribution transport error propagated up from `DistClient`.
    #[error("distribution transport error: {0}")]
    Transport(#[from] dreamvm_distribution::DistError),
}
