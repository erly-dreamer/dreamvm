//! Canonical RPC call envelope shared across sibling BIF-codec crates.

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// A fully-encoded RPC call ready to hand to [`crate::rpc::Rpc::call`].
///
/// Each sibling BIF-codec crate (for example `erly-net-kernel`,
/// `erly-global`, `erly-supervisor`) exposes encoder functions that return
/// this type. The caller feeds it directly to `Rpc::call`:
///
/// ```ignore
/// let env = erly_net_kernel::encode_get_state_call();
/// let (id, msg) = rpc.call(env.module, env.function, env.args);
/// ```
///
/// Defined here rather than in each codec sibling so the type is identical
/// across crates with no conversion overhead.
#[derive(Debug, Clone)]
pub struct RpcEnvelope {
    /// The module to invoke on the remote node.
    pub module: Atom,
    /// The function to invoke.
    pub function: Atom,
    /// Call arguments as a proper Erlang list, or [`Term::Nil`] for BIFs
    /// that take no arguments.
    pub args: Term,
    /// Short human-readable label used in error messages (e.g.
    /// `"net_kernel:get_state"`).
    pub label: &'static str,
}

/// A typed RPC request paired with its reply decoder.
///
/// Implemented by request structs in sans-io BIF-codec crates so `-blocking`
/// and `-tokio` clients drive any typed RPC in one call (`client.call(...)`)
/// without duplicating `(encode_*_call, parse_*_reply)` wiring across runtimes.
pub trait RpcCall {
    /// Decoded value returned when the peer's reply matches the expected shape.
    type Output;
    /// Codec-level decode or `{badrpc, Reason}` error type.
    type Error;

    /// Encode this request into its outbound [`RpcEnvelope`].
    fn into_envelope(self) -> RpcEnvelope;

    /// Decode the peer's reply [`Term`] for the call identified by `label`.
    fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error>;
}

/// A typed fire-and-forget `rpc:cast` request.
pub trait RpcCast {
    /// Encode this cast into its outbound [`RpcEnvelope`].
    fn into_envelope(self) -> RpcEnvelope;
}

impl RpcCast for RpcEnvelope {
    fn into_envelope(self) -> RpcEnvelope {
        self
    }
}
