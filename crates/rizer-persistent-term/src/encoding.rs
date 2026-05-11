//! ETF encoding for `persistent_term` BIF RPC envelopes.
//!
//! One entry point per BIF:
//!
//! - [`encode_get_all_call`] -- `persistent_term:get/0`
//! - [`encode_get_call`] -- `persistent_term:get/1`
//! - [`encode_get_default_call`] -- `persistent_term:get/2`
//! - [`encode_info_call`] -- `persistent_term:info/0`
//!
//! All BIFs are implemented as NIFs in the BEAM runtime
//! (`erts/preloaded/src/persistent_term.erl`); they are called via
//! `rpc:call/4` like any other remote function call.
//!
//! Reference: `erts/preloaded/src/persistent_term.erl`
//! - `get/0` spec: lines 173-176 (returns `[{key(), value()}]`)
//! - `get/1` spec: lines 192-196 (raises `badarg` when key absent)
//! - `get/2` spec: lines 211-216 (returns Default when key absent)
//! - `info/0` spec: lines 229-234 (returns `#{count, memory}` map)

use rizer_etf::Term;
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// Per-call envelope ready to feed to `rizer_rpc::Rpc::call`.
#[derive(Debug, Clone)]
pub struct RpcEnvelope {
    /// Module name (`persistent_term`).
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

/// Encode a `persistent_term:get/0` envelope.
///
/// Returns the entire persistent term dictionary as a list of
/// `{Key, Value}` 2-tuples. Both Key and Value are arbitrary `term()`.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/0` spec,
/// lines 173-176.
pub fn encode_get_all_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("persistent_term"),
        function: known_atom("get"),
        args: Term::Nil,
        label: "persistent_term:get/0",
    }
}

/// Encode a `persistent_term:get/1` envelope.
///
/// Returns the value for the given Key if present. If the Key is not
/// present, the BIF raises `error:badarg`; `rpc:call/4` wraps this as
/// `{badrpc, {'EXIT', {badarg, Stacktrace}}}`. The decoder maps that
/// specific shape to `Ok(None)`.
///
/// Key is an arbitrary `term()` per `key() :: term()` (line 144).
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/1` spec,
/// lines 192-196.
pub fn encode_get_call(key: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("persistent_term"),
        function: known_atom("get"),
        args: list1(key),
        label: "persistent_term:get/1",
    }
}

/// Encode a `persistent_term:get/2` envelope.
///
/// Returns the value for the given Key if present, or Default if the
/// Key is absent. The BIF never raises `badarg`. From the codec's
/// perspective there is no way to distinguish "key present with value ==
/// default" from "key absent"; the caller chose the default and the
/// decoder returns the value term unconditionally.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/2` spec,
/// lines 211-216.
pub fn encode_get_default_call(key: Term, default: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("persistent_term"),
        function: known_atom("get"),
        args: list2(key, default),
        label: "persistent_term:get/2",
    }
}

/// Encode a `persistent_term:info/0` envelope.
///
/// Returns a map `#{count := non_neg_integer(), memory := non_neg_integer()}`
/// with both keys guaranteed to be present.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::info/0` spec,
/// lines 229-234.
pub fn encode_info_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("persistent_term"),
        function: known_atom("info"),
        args: Term::Nil,
        label: "persistent_term:info",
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

/// Build a two-element proper list.
fn list2(a: Term, b: Term) -> Term {
    Term::List {
        elements: vec![a, b],
        tail: Box::new(Term::Nil),
    }
}

/// Intern a statically-known UTF-8 atom.
fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
