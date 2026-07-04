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

    /// A custom `epmd_module` is configured (`-epmd_module Mod` /
    /// `-kernel epmd_module Mod`) but no [`NativeCallbackHandle`] was threaded
    /// into the coordinator, so its BEAM callbacks cannot be invoked.
    ///
    /// DREAM's distribution transport (registration + peer port resolution) is
    /// Rust-native: the coordinator drives registration and `port_please`
    /// directly rather than running the OTP `inet_tcp_dist` / `erl_epmd`
    /// bytecode. A custom `epmd_module` supplies `register_node/3` (at listen)
    /// and `port_please/2` (at connect); the coordinator honours it by applying
    /// those BEAM callbacks via the native-callback-into-BEAM primitive
    /// ([`crate::node::DreamNode::with_native_callback_handle`]). When the
    /// coordinator was built WITHOUT that handle (e.g. a standalone test harness
    /// with no VM), there is no way to call into BEAM, so rather than SILENTLY
    /// contacting `epmd` -- the exact surprise a custom module was named to avoid
    /// -- the coordinator fails loud here, naming the callback it would have
    /// invoked. The daemon boot path always threads the handle, so this fires
    /// only for a misconfigured embedding.
    ///
    /// The default `erl_epmd` module (contact an `epmd` daemon) and DREAM's
    /// additive `ERL_DIST_PORT` bypass never reach this arm.
    ///
    /// # OTP citation
    ///
    /// `net_kernel:epmd_module/0` (`lib/kernel/src/net_kernel.erl:2509`) resolves
    /// the module; `inet_tcp_dist.erl` `fam_listen` calls
    /// `EpmdMod:register_node(Name, Port, Family)` and `fam_setup` calls
    /// `EpmdMod:port_please(Name, Ip)`.
    #[error(
        "custom epmd_module '{module}' is configured but the coordinator has no \
         native-callback handle to invoke its '{callback}' callback; the daemon \
         threads one at boot -- an embedding without a VM cannot use a custom \
         epmd_module"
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
    /// # OTP citation
    ///
    /// `inet_tcp_dist.erl` `fam_listen` aborts its `maybe` chain when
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

    /// A distribution transport error propagated up from `DistClient`.
    #[error("distribution transport error: {0}")]
    Transport(#[from] dreamvm_distribution::DistError),
}
