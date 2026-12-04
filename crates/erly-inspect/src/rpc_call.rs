//! Shared sans-I/O RPC envelope and typed query codec trait.

use erly_etf::Term;
use erly_symbols::Atom;

/// A sans-I/O RPC call envelope (`module:function(args...)`).
#[derive(Debug, Clone, PartialEq)]
pub struct RpcEnvelope {
    /// Target Erlang module.
    pub module: Atom,
    /// Target exported function.
    pub function: Atom,
    /// Positional argument terms.
    pub args: Vec<Term>,
}

/// Typed stateless RPC query codec.
pub trait RpcCall {
    /// Decoded result type on success.
    type Output;
    /// Typed decode or `{badrpc, Reason}` error type.
    type Error;

    /// Encode this query into an outbound [`RpcEnvelope`].
    fn encode(&self) -> RpcEnvelope;

    /// Decode a peer reply [`Term`] into `Self::Output`.
    fn decode(reply: Term) -> Result<Self::Output, Self::Error>;
}

/// Convert a wire [`erly_dist::rpc::RpcEnvelope`] into an [`RpcEnvelope`].
///
/// The input envelope is built by this crate's own `encode()` descriptors,
/// whose args are always `Term::Nil` or a proper list, so the conversion
/// moves the element vector without re-validating list extent: an improper
/// tail or a non-list container cannot be produced by current callers.
pub(crate) fn from_wire_envelope(env: crate::deps::erly_rpc::RpcEnvelope) -> RpcEnvelope {
    let mut args_term = env.args;
    let args = match &mut args_term {
        Term::Nil => Vec::new(),
        Term::List { elements, .. } => std::mem::take(elements),
        other => vec![std::mem::replace(other, Term::Nil)],
    };
    RpcEnvelope {
        module: env.module,
        function: env.function,
        args,
    }
}
