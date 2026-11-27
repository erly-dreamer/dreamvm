//! ETF encoding for `persistent_term` BIF RPC envelopes.
//!
//! One entry point per BIF:
//!
//! - [`encode_get_all_call`] -- `persistent_term:get/0`
//! - [`encode_get_call`] -- `persistent_term:get/1`
//! - [`encode_get_default_call`] -- `persistent_term:get/2`
//! - [`encode_info_call`] -- `persistent_term:info/0`
//! - [`encode_put_call`] -- `persistent_term:put/2`
//! - [`encode_put_new_call`] -- `persistent_term:put_new/2`
//! - [`encode_erase_call`] -- `persistent_term:erase/1`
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
//! - `put/2` spec: lines 248-252 (returns `'ok'`)
//! - `put_new/2` spec: lines 254-269 (returns `'ok'` or raises `badarg`)
//! - `erase/1` spec: lines 160-164 (returns `boolean()`)

use erly_etf::Term;
use erly_symbols::Atom;

pub use crate::deps::erly_rpc::RpcEnvelope;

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
        module: Atom::known("persistent_term"),
        function: Atom::known("get"),
        args: Term::Nil,
        label: "persistent_term:get/0",
    }
}

/// Encode the `persistent_term:get/1` value probe.
///
/// The probe is framed peer-side as `lists:map(fun persistent_term:get/1,
/// [Key])`: a present key returns `[Value]`, and every stored term,
/// including one shaped like `rpc:call`'s own `{badrpc, _}` envelope,
/// arrives inside that 1-element list frame. A genuinely absent key
/// raises `badarg` *inside* the map fun; the exception propagates out of
/// the rex worker and comes back as
/// `{badrpc, {'EXIT', {badarg, Stacktrace}}}` *outside* the frame
/// (`rpc.erl` `execute_call/3`). The decoder tells absence from data by
/// the frame, so no stored value is misclassified.
///
/// Key is an arbitrary `term()` per `key() :: term()` (line 145).
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/1` spec,
/// lines 192-196.
pub fn encode_get_call(key: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("lists"),
        function: Atom::known("map"),
        args: list2(get_export_fun(1), list1(key)),
        label: "lists:map(persistent_term:get/1)",
    }
}

/// Encode the `persistent_term:get/2` value probe.
///
/// The probe is framed peer-side as `lists:zipwith(fun
/// persistent_term:get/2, [Key], [Default])`: the peer returns
/// `[Value]` for the stored value and `[Default]` for an absent key,
/// so every stored/default term, including one shaped like
/// `rpc:call`'s own `{badrpc, _}` envelope, arrives inside the
/// 1-element list frame. `get/2` never raises, so the frame is the
/// success shape and a bare `{badrpc, _}` can only be an RPC-layer
/// failure. From the codec's perspective there is no way to distinguish
/// "key present with value == default" from "key absent"; the caller
/// chose the default and the decoder returns the framed term as data.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/2` spec,
/// lines 211-216.
pub fn encode_get_default_call(key: Term, default: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("lists"),
        function: Atom::known("zipwith"),
        args: list3(get_export_fun(2), list1(key), list1(default)),
        label: "lists:zipwith(persistent_term:get/2)",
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
        module: Atom::known("persistent_term"),
        function: Atom::known("info"),
        args: Term::Nil,
        label: "persistent_term:info",
    }
}

/// Encode a `persistent_term:put/2` envelope.
///
/// Stores `value` under `key`. The BIF returns the atom `ok`. An equal
/// replacement does nothing and returns quickly; inserting a new key retires
/// no old term. Replacing an existing key with a different value retires that
/// old term: when it does not fit in one machine word, OTP schedules a global
/// GC before `put/2` returns; an immediate old value is released without one.
///
/// Both Key and Value are arbitrary `term()` per `key() :: term()` (line 145)
/// and `value() :: term()` (line 147).
///
/// Reference: `erts/preloaded/src/persistent_term.erl::put/2` spec,
/// lines 248-252.
pub fn encode_put_call(key: Term, value: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("persistent_term"),
        function: Atom::known("put"),
        args: list2(key, value),
        label: "persistent_term:put/2",
    }
}

/// Encode a `persistent_term:put_new/2` envelope.
///
/// Stores `value` under `key` only when the key is absent. OTP returns `ok`
/// for a new key and for an existing key with the same value. An existing key
/// with a different value raises `badarg`, which `rpc:call/4` wraps in a
/// `{badrpc, Reason}` envelope.
///
/// This BIF is available on OTP 28.4 and later.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::put_new/2` spec,
/// lines 254-269; implementation in
/// `erts/emulator/beam/erl_bif_persistent.c::put_common`.
pub fn encode_put_new_call(key: Term, value: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("persistent_term"),
        function: Atom::known("put_new"),
        args: list2(key, value),
        label: "persistent_term:put_new/2",
    }
}

/// Encode a `persistent_term:erase/1` envelope.
///
/// Removes the persistent term stored under `key`. The BIF returns `true` if
/// a term was associated with the key, or `false` if no term was associated
/// with the key. It never raises `badarg` for an absent key. A removed
/// value that fits in one machine word is released directly; otherwise a
/// global GC is scheduled before the call returns.
///
/// Key is an arbitrary `term()` per `key() :: term()` (line 145).
///
/// Reference: `erts/preloaded/src/persistent_term.erl::erase/1` spec,
/// lines 160-164.
pub fn encode_erase_call(key: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("persistent_term"),
        function: Atom::known("erase"),
        args: list1(key),
        label: "persistent_term:erase/1",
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

/// Build a three-element proper list.
fn list3(a: Term, b: Term, c: Term) -> Term {
    Term::List {
        elements: vec![a, b, c],
        tail: Box::new(Term::Nil),
    }
}

/// `fun persistent_term:get/Arity` as an `EXPORT_EXT` external fun.
///
/// OTP decodes an external fun into a locally applicable fun, which is
/// what lets the value probes above execute the BIF inside a peer-side
/// `lists:map` / `lists:zipwith` worker.
fn get_export_fun(arity: u8) -> Term {
    Term::Export(erly_etf::Export {
        module: Atom::known("persistent_term"),
        function: Atom::known("get"),
        arity,
    })
}
