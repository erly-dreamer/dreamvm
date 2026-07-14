//! Canonical RPC call envelope shared across sibling BIF-codec crates.

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// A fully-encoded RPC call ready to hand to [`crate::Rpc::call`].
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
