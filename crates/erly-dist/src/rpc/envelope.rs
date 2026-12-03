//! Canonical RPC call envelope shared across sibling BIF-codec crates.

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// A fully-encoded RPC call ready to hand to [`crate::rpc::Rpc::call`].
///
/// Each sibling BIF-codec module (for example `erly-inspect`'s
/// `net_kernel`, `sys`, and `system_info` modules) exposes encoder
/// functions that return this type. The caller feeds it directly to
/// `Rpc::call`:
///
/// ```ignore
/// let env = erly_inspect::net_kernel::encode_get_state_call();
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

/// Stateless RPC call envelope with owned `module` / `function` atoms and
/// an owned argument list (`Vec<Term>`).
///
/// What is borrowed is the producing query, not this value: [`QueryCall`]
/// codecs encode from `&self` into an owned `RpcCallEnvelope` when their
/// arguments are built as a `Vec<Term>` rather than a pre-wrapped [`Term`]
/// list. Converts into the wire [`RpcEnvelope`] via
/// [`RpcCallEnvelope::into_wire_envelope`] or [`From`].
#[derive(Debug, Clone, PartialEq)]
pub struct RpcCallEnvelope {
    /// The module to invoke on the remote node.
    pub module: Atom,
    /// The function to invoke.
    pub function: Atom,
    /// Call arguments in order (encoded as an Erlang proper list on the wire).
    pub args: Vec<Term>,
}

/// Type alias for [`RpcCallEnvelope`].
pub type StatelessRpcEnvelope = RpcCallEnvelope;

impl RpcCallEnvelope {
    /// Construct a new stateless RPC call envelope.
    pub fn new(module: Atom, function: Atom, args: Vec<Term>) -> Self {
        Self {
            module,
            function,
            args,
        }
    }

    /// Convert this `Vec<Term>` envelope into a wire [`RpcEnvelope`] with `label`.
    pub fn into_wire_envelope(self, label: &'static str) -> RpcEnvelope {
        let args = if self.args.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements: self.args,
                tail: Box::new(Term::Nil),
            }
        };
        RpcEnvelope {
            module: self.module,
            function: self.function,
            args,
            label,
        }
    }
}

impl From<RpcCallEnvelope> for RpcEnvelope {
    fn from(value: RpcCallEnvelope) -> Self {
        value.into_wire_envelope("rpc:call")
    }
}

/// Borrowed stateless RPC query codec paired with a context-free reply decoder.
///
/// Unlike [`RpcCall`] (which consumes `self` and threads a static `label` into
/// `decode_reply`), [`QueryCall`] borrows `&self` to produce an
/// [`RpcCallEnvelope`] and decodes the reply [`Term`] directly.
pub trait QueryCall {
    /// Decoded value returned when the peer's reply matches the expected shape.
    type Output;
    /// Codec-level decode or `{badrpc, Reason}` error type.
    type Error;

    /// Diagnostic call label surfaced on transport/timeout errors.
    fn label(&self) -> &'static str {
        "rpc:call"
    }

    /// Encode this query into an [`RpcCallEnvelope`].
    fn encode(&self) -> RpcCallEnvelope;

    /// Decode the peer's reply [`Term`].
    fn decode(reply: Term) -> Result<Self::Output, Self::Error>;
}
