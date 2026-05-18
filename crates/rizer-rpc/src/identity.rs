//! Identity types for the RPC state machine.

use std::fmt;
use std::num::NonZeroU32;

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
/// `creation` is [`NonZeroU32`], enforcing at the type level that RPC
/// over distribution requires the EPMD-assigned creation: `creation == 0`
/// is the pre-distribution / local-encoding marker (ADR 0012; see the
/// asymmetric [`rizer_symbols::Pid`] case) and is not a valid
/// distribution-tier identity. [`Rpc::new`] is therefore infallible.
///
/// [`Rpc::new`]: crate::Rpc::new
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalCaller {
    /// The full node name (`name@host` format) for the local node.
    pub node: NodeName,
    /// The creation counter assigned by EPMD at registration time.
    /// Non-zero by construction; see the type-level doc for the
    /// protocol reasoning and ADR 0012 for the Pid asymmetry.
    pub creation: NonZeroU32,
}

impl LocalCaller {
    /// Construct from a typed non-zero creation.
    pub fn new(node: NodeName, creation: NonZeroU32) -> Self {
        Self { node, creation }
    }

    /// Try to construct from a raw `u32` creation. Returns `None` if
    /// `creation == 0` -- not a valid distribution-tier identity per
    /// ADR 0012 (creation == 0 is the pre-distribution / local-encoding
    /// marker; see `rizer_symbols::Pid` doc for the asymmetric Pid case).
    pub fn try_from_raw(node: NodeName, creation: u32) -> Option<Self> {
        NonZeroU32::new(creation).map(|c| Self::new(node, c))
    }
}

/// Error returned by `TryFrom<&HandshakeIdentity> for LocalCaller` when the
/// handshake's creation is zero (a valid wire value but not a valid
/// distribution-tier caller identity).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZeroCreation;

impl fmt::Display for ZeroCreation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "handshake creation was zero; not valid for distribution-tier RPC \
             (zero is the pre-distribution / local-encoding marker per ADR 0012)"
        )
    }
}

impl std::error::Error for ZeroCreation {}

impl TryFrom<&rizer_erldist::HandshakeIdentity> for LocalCaller {
    type Error = ZeroCreation;

    fn try_from(h: &rizer_erldist::HandshakeIdentity) -> Result<Self, Self::Error> {
        Self::try_from_raw(h.node_name.clone(), h.creation()).ok_or(ZeroCreation)
    }
}
