//! Canonical RPC call envelope shared across all phase-9.5 codec siblings.

use rizer_etf::Term;
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// A fully-encoded RPC call ready to hand to [`crate::Rpc::call`].
///
/// Each phase-9.5 codec crate (e.g. `rizer-net-kernel`, `rizer-global`,
/// `rizer-supervisor`, ...) exposes encoder functions that return this type.
/// The caller feeds it directly to `Rpc::call`:
///
/// ```ignore
/// let env = rizer_net_kernel::encode_get_state_call();
/// let (id, msg) = rpc.call(env.module, env.function, env.args);
/// ```
///
/// Defined here (in `rizer-rpc`) rather than in each codec sibling so the
/// type is identical across crates with no conversion overhead. Per ADR 0011
/// (consolidation-sweep enumeration discipline): identity types live once.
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
