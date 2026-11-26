//! The error contract every `-blocking` wrapper's error type implements.

use std::error::Error as StdError;

use crate::blocking::DistBlockingError;
use crate::rpc::ZeroCreation;

/// The blocking-drive-loop failure modes a
/// [`BlockingClient`](crate::blocking::rpc::BlockingClient) can produce, expressed as
/// constructors so each wrapper crate keeps its own typed error enum.
///
/// Every `-blocking` wrapper error carries the standard `Connect` /
/// `Adapter` / `RpcTimeout` / `NodeDown` / `ZeroCreation` variants
/// (alongside its domain-specific decode errors); implementing this trait
/// lets the shared `BlockingClient` build those variants without knowing
/// the concrete type. The implementation is mechanical, one constructor
/// per variant:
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
/// # Re-exports the implementor owes
///
/// Implementing this trait puts two [`crate::rpc`] types into the wrapper's
/// own public surface, so the wrapper has to make them nameable from its
/// root:
///
/// ```ignore
/// pub use erly_dist::rpc::{Rpc, ZeroCreation};
/// ```
///
/// [`ZeroCreation`] arrives through `from_zero_creation` and ends up in
/// the error enum's own variant; [`Rpc`](crate::rpc::Rpc) arrives through
/// the `with_adapter` constructor every wrapper offers. Without the
/// re-exports a consumer who matches the variant, or calls
/// `with_adapter`, has to take `erly-dist` as a direct dependency purely
/// to spell a type this crate handed them -- which
/// `cargo xtask check-reexports` fails on. The obligation is structural
/// rather than per-crate, which is why it is written here and not left
/// to each wrapper to rediscover.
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
