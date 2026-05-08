//! Identity types for the Erlang distribution handshake.

use rizer_symbols::NodeName;

use crate::DFlags;

/// The role of a node in a distribution handshake.
///
/// The initiator sends the first `send_name` message; the acceptor waits
/// for it. The wire-format rules for each step differ slightly between
/// the two roles, mirroring the OTP `dist_util.erl` state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HandshakeRole {
    /// This node opens the connection and sends `send_name` first.
    Initiator,
    /// This node listens for an incoming `send_name` before responding.
    Acceptor,
}

/// The local node's identity as announced in the distribution handshake.
///
/// `creation` must be non-zero (per the `Pid` invariant in
/// `rizer-symbols`; `dist.h` reserves zero as the "no creation"
/// sentinel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeIdentity {
    /// The full node name (`name@host` format).
    pub node_name: NodeName,
    /// The creation counter, assigned by EPMD at registration time.
    /// Must be non-zero.
    pub creation: u32,
    /// Whether this node is the initiator or acceptor in the handshake.
    pub role: HandshakeRole,
    /// The capability flags this node announces to the peer.
    pub dflags: DFlags,
}

/// The validated identity of a remote peer after a successful handshake.
///
/// Distinct from [`HandshakeIdentity`] because the peer's creation is
/// read from the wire and validated, rather than asserted locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    /// The full node name of the remote peer.
    pub name: NodeName,
    /// The creation counter of the remote peer, validated non-zero.
    pub creation: u32,
}
