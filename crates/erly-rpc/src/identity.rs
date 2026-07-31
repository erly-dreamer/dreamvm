//! Identity types for the RPC state machine.

use std::fmt;
use std::num::NonZeroU32;

use erly_symbols::NodeName;

/// The local node identity the RPC state machine claims on the wire.
///
/// Both fields must match the values negotiated by the underlying
/// [`erly_erldist::Handshake`]: `node` corresponds to the local node
/// name used during the handshake, and `creation` corresponds to the
/// local creation counter negotiated at that time. The state machine
/// generates fresh pids and references off this base; callers do not
/// pass pids in themselves.
///
/// `creation` is [`NonZeroU32`], enforcing at the type level that RPC
/// over distribution requires the EPMD-assigned creation: `creation == 0`
/// is the pre-distribution / local-encoding marker (see the asymmetric
/// [`erly_symbols::Pid`] case) and is not a valid distribution-tier
/// identity. [`Rpc::new`] is therefore infallible.
///
/// [`Rpc::new`]: crate::Rpc::new
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalCaller {
    /// The full node name (`name@host` format) for the local node.
    pub node: NodeName,
    /// The creation counter assigned by EPMD at registration time.
    /// Non-zero by construction; see the type-level doc for the
    /// protocol reasoning.
    pub creation: NonZeroU32,
}

impl LocalCaller {
    /// Construct from a typed non-zero creation.
    pub fn new(node: NodeName, creation: NonZeroU32) -> Self {
        Self { node, creation }
    }

    /// Try to construct from a raw `u32` creation. Returns `None` if
    /// `creation == 0`: not a valid distribution-tier identity, since
    /// zero is the pre-distribution / local-encoding marker (see the
    /// asymmetric [`erly_symbols::Pid`] case).
    pub fn try_from_raw(node: NodeName, creation: u32) -> Option<Self> {
        NonZeroU32::new(creation).map(|c| Self::new(node, c))
    }
}

/// Error returned by `TryFrom<&HandshakeIdentity> for LocalCaller` when the
/// handshake's creation is zero (a valid wire value but not a valid
/// distribution-tier caller identity).
///
/// # Re-exporting this
///
/// Every `-blocking` and `-tokio` client wrapper ends up carrying this
/// in a variant of its own error enum -- the blocking side through
/// [`BlockingError::from_zero_creation`], the tokio side by calling
/// `LocalCaller::try_from` in its constructor -- so every one of them
/// owes a root re-export:
///
/// ```ignore
/// pub use erly_rpc::{Rpc, ZeroCreation};
/// ```
///
/// [`Rpc`](crate::Rpc) rides along because the wrappers' `with_adapter` constructor
/// takes it. Without the re-exports a consumer who matches the variant
/// has to take `erly-rpc` as a direct dependency purely to spell a type
/// the wrapper handed them, which `cargo xtask check-reexports` fails
/// on. The obligation is structural, not per-crate, so it is recorded
/// here rather than left for each wrapper to rediscover.
///
/// [`BlockingError::from_zero_creation`]:
///     https://docs.rs/erly-rpc-blocking/latest/erly_rpc_blocking/trait.BlockingError.html
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZeroCreation;

impl fmt::Display for ZeroCreation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "handshake creation was zero; not valid for distribution-tier RPC \
             (zero is the pre-distribution / local-encoding marker)"
        )
    }
}

impl std::error::Error for ZeroCreation {}

impl TryFrom<&erly_erldist::HandshakeIdentity> for LocalCaller {
    type Error = ZeroCreation;

    fn try_from(h: &erly_erldist::HandshakeIdentity) -> Result<Self, Self::Error> {
        Self::try_from_raw(h.node_name.clone(), h.creation()).ok_or(ZeroCreation)
    }
}
