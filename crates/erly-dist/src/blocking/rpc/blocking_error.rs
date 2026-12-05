//! The error contract every embedding host's error type implements.

use std::error::Error as StdError;

use crate::blocking::DistBlockingError;
use crate::rpc::ZeroCreation;

/// The blocking-drive-loop failure modes a
/// [`BlockingClient`](crate::blocking::rpc::BlockingClient) can produce, expressed as
/// constructors so each embedding host keeps its own typed error enum.
///
/// The trait requires only the five constructors below; it imposes no
/// variant names. The one-variant-per-constructor shape in the example
/// (alongside the host's domain-specific decode errors) is the common host
/// choice, not a contract of this trait; a host may fold several
/// constructors into fewer variants if that fits its error model:
///
/// ```ignore
/// impl BlockingError for MyClientError {
///     fn from_connect(e: DistBlockingError) -> Self { Self::Connect(e) }
///     fn from_adapter(e: Box<dyn Error + Send + Sync>) -> Self { Self::Adapter(e) }
///     fn from_rpc_timeout(call: &'static str) -> Self { Self::RpcTimeout { call } }
///     fn from_node_down(call: &'static str) -> Self { Self::NodeDown { call } }
///     fn from_zero_creation(e: ZeroCreation) -> Self { Self::ZeroCreation(e) }
/// }
/// ```
///
/// # Re-exports hosts typically choose
///
/// [`ZeroCreation`] arrives through `from_zero_creation` and ends up in
/// the error enum's own variant; [`Rpc`](crate::rpc::Rpc) arrives through
/// the `with_adapter` constructor every host offers. A host that re-exports
/// both from its own root:
///
/// ```ignore
/// pub use erly_dist::rpc::{Rpc, ZeroCreation};
/// ```
///
/// lets consumers match the variant and call `with_adapter` without
/// spelling those types through `erly_dist` paths. That re-export is a
/// host-side choice; the trait itself requires nothing beyond the
/// constructors. Every host embedding this client faces the same naming
/// question, which is why the pattern is written here rather than left to
/// each host to rediscover.
pub trait BlockingError: Sized {
    /// Connect / dist-handshake failure during [`BlockingClient::connect`].
    ///
    /// [`BlockingClient::connect`]: crate::blocking::rpc::BlockingClient::connect
    fn from_connect(err: DistBlockingError) -> Self;

    /// A mid-call control-plane error from the underlying adapter (its typed
    /// error, boxed to keep the wrapper error open over any adapter).
    fn from_adapter(err: Box<dyn StdError + Send + Sync>) -> Self;

    /// The RPC round-trip exceeded the per-call timeout. `call` names the
    /// remote operation that was outstanding.
    fn from_rpc_timeout(call: &'static str) -> Self;

    /// The dist channel went down before the reply arrived. `call` names the
    /// remote operation that was outstanding.
    fn from_node_down(call: &'static str) -> Self;

    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not valid for distribution-tier RPC (zero is the
    /// pre-distribution / local-encoding marker).
    ///
    /// [`HandshakeIdentity`]: crate::HandshakeIdentity
    fn from_zero_creation(source: ZeroCreation) -> Self;
}
