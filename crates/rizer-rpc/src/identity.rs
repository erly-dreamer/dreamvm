//! Identity types for the RPC state machine.

use rizer_symbols::NodeName;

/// The local node identity the RPC state machine claims on the wire.
///
/// Both fields must match the values negotiated by the underlying
/// [`rizer_erldist::Handshake`]: `node` corresponds to the local node
/// name used during the handshake, and `creation` corresponds to the
/// local creation counter negotiated at that time. The state machine
/// generates fresh pids and references off this base; consumers do not
/// pass pids in themselves.
///
/// `creation` must be non-zero. RPC over distribution requires
/// the EPMD-assigned creation so the remote `gen_server`'s reply
/// path can find the calling process; `creation == 0` is the
/// pre-distribution / local-encoding marker (ADR 0012) and is
/// not a valid distribution-tier identity. The `Rpc::new`
/// constructor validates this; a zero `creation` produces
/// `RpcEncodeError::InvalidLocalCreation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCaller {
    /// The full node name (`name@host` format) for the local node.
    pub node: NodeName,
    /// The creation counter assigned by EPMD at registration time.
    /// Must be non-zero; see the type-level doc for the protocol
    /// reasoning.
    pub creation: u32,
}
