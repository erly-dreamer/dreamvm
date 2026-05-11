//! ETF encoding for `global` BIF RPC envelopes.
//!
//! One entry point per public `GlobalLive` method:
//!
//! - [`encode_registered_names_call`] -- `global:registered_names()`
//! - [`encode_whereis_name_call`] -- `global:whereis_name(Name)`
//!
//! Both always encode the exact arity defined in OTP's `global` module.
//! Names are arbitrary `term()` per the OTP type definition; callers
//! pass `Term` directly.

use rizer_etf::Term;
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// Per-call envelope ready to feed to `rizer_rpc::Rpc::call`.
#[derive(Debug, Clone)]
pub struct RpcEnvelope {
    /// Module name (`global`).
    pub module: Atom,
    /// Function name.
    pub function: Atom,
    /// Call arguments as a proper Erlang list (or `Term::Nil` for no args).
    pub args: Term,
    /// A short label used in error messages.
    pub label: &'static str,
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode a `global:registered_names()` envelope.
///
/// Reply is a list of arbitrary `Term` values (the registered names). Order
/// is whatever OTP's ETS table-scan returns; the decoder preserves it verbatim.
///
/// Reference: `lib/kernel/src/global.erl::registered_names/0` spec,
/// lines 531-535.
pub fn encode_registered_names_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("global"),
        function: known_atom("registered_names"),
        args: Term::Nil,
        label: "global:registered_names",
    }
}

/// Encode a `global:whereis_name(Name)` envelope.
///
/// Reply is a `pid()` when the name is registered, or the atom `undefined`
/// when it is not. The decoder maps `undefined` to `Ok(None)`.
///
/// `Name` is an arbitrary `term()` per the OTP type definition
/// (`Name :: term()`); callers that know their names are atoms can pass
/// `Term::Atom(...)` directly.
///
/// Reference: `lib/kernel/src/global.erl::whereis_name/1` spec,
/// lines 380-383.
pub fn encode_whereis_name_call(name: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("global"),
        function: known_atom("whereis_name"),
        args: list1(name),
        label: "global:whereis_name",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Build a one-element proper list.
fn list1(elem: Term) -> Term {
    Term::List {
        elements: vec![elem],
        tail: Box::new(Term::Nil),
    }
}

/// Intern a statically-known UTF-8 atom.
fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
