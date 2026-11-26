//! ETF encoding for `global` BIF RPC envelopes.
//!
//! One entry point per public `GlobalClient` method:
//!
//! - [`encode_registered_names_call`] (`global:registered_names()`)
//! - [`encode_whereis_name_call`] (`global:whereis_name(Name)`)
//! - [`encode_register_name_call`] (`global:register_name(Name, Pid)`)
//! - [`encode_unregister_name_call`] (`global:unregister_name(Name)`)
//! - [`encode_re_register_name_call`] (`global:re_register_name(Name, Pid)`)
//! - [`encode_set_lock_call`] (`global:set_lock(Id)`)
//! - [`encode_set_lock_nodes_call`] (`global:set_lock(Id, Nodes)`)
//! - [`encode_set_lock_retries_call`] (`global:set_lock(Id, Nodes, Retries)`)
//! - [`encode_del_lock_call`] (`global:del_lock(Id)`)
//! - [`encode_del_lock_nodes_call`] (`global:del_lock(Id, Nodes)`)
//!
//! All encoders always encode the exact arity defined in OTP's `global`
//! module. Names are arbitrary `term()` per the OTP type definition;
//! callers pass `Term` directly.
//!
//! ## `register_name/2` and `re_register_name/2`: no fun crosses the wire
//!
//! `register_name/3` and `re_register_name/3` take an explicit `Resolve`
//! conflict-resolution fun (`global.erl` lines 448, 515) and are out of
//! domain: a Rust closure cannot be serialised as an Erlang fun across the
//! dist channel. The 2-arity forms shipped here use OTP's default resolver
//! (`fun random_exit_name/3`) internally on the *peer* node -- the fun
//! never crosses the RPC boundary, so `register_name/2` and
//! `re_register_name/2` are legitimately callable over RPC.

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::{Atom, NodeName, Pid};

use crate::global::types::{LockId, LockRetries};

pub use crate::deps::erly_rpc::RpcEnvelope;

/// One call label per operation, shared by the owned wire envelopes in
/// this module and the borrowed [`crate::rpc_call::RpcCall`] descriptors
/// in `calls.rs`, so reply diagnostics name the same call on both routes.
pub(crate) mod labels {
    pub(crate) const REGISTERED_NAMES: &str = "global:registered_names";
    pub(crate) const WHEREIS_NAME: &str = "global:whereis_name";
    pub(crate) const REGISTER_NAME: &str = "global:register_name";
    pub(crate) const UNREGISTER_NAME: &str = "global:unregister_name";
    pub(crate) const RE_REGISTER_NAME: &str = "global:re_register_name";
    pub(crate) const SET_LOCK_1: &str = "global:set_lock/1";
    pub(crate) const SET_LOCK_2: &str = "global:set_lock/2";
    pub(crate) const SET_LOCK_3: &str = "global:set_lock/3";
    pub(crate) const DEL_LOCK_1: &str = "global:del_lock/1";
    pub(crate) const DEL_LOCK_2: &str = "global:del_lock/2";
    pub(crate) const SYNC_0: &str = "global:sync/0";
    pub(crate) const SYNC_1: &str = "global:sync/1";
    pub(crate) const DISCONNECT_0: &str = "global:disconnect/0";
    pub(crate) const INFO_0: &str = "global:info/0";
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
        module: Atom::known("global"),
        function: Atom::known("registered_names"),
        args: Term::Nil,
        label: labels::REGISTERED_NAMES,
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
        module: Atom::known("global"),
        function: Atom::known("whereis_name"),
        args: list1(name),
        label: labels::WHEREIS_NAME,
    }
}

/// Encode a `global:register_name(Name, Pid)` envelope.
///
/// Reply is `yes` (registration succeeded) or `no` (the name is already
/// registered, or -- under OTP's default duplicate-PID policy -- `Pid` is
/// already registered under a different name; Kernel's
/// `global_multi_name_action = allow` opts out of the duplicate-PID
/// rejection). Decoded by [`crate::global::parse_register_name_reply`] to
/// `true` / `false`.
///
/// Uses OTP's default conflict-resolution fun internally -- see the module
/// docs for why no fun crosses the wire.
///
/// Reference: `lib/kernel/src/global.erl::register_name/2` spec,
/// lines 399-402.
pub fn encode_register_name_call(name: Term, pid: Pid) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("register_name"),
        args: list2(name, Term::Pid(pid)),
        label: labels::REGISTER_NAME,
    }
}

/// Encode a `global:unregister_name(Name)` envelope.
///
/// Reply is always the literal atom `ok`, whether or not `Name` was
/// registered (`global.erl::unregister_name/1` lines 487-500: both the
/// already-unregistered short-circuit and the multi-call removal path
/// return `ok`). Decoded by [`crate::global::parse_unregister_name_reply`] to `()`.
///
/// Reference: `lib/kernel/src/global.erl::unregister_name/1` spec,
/// lines 485-486.
pub fn encode_unregister_name_call(name: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("unregister_name"),
        args: list1(name),
        label: labels::UNREGISTER_NAME,
    }
}

/// Encode a `global:re_register_name(Name, Pid)` envelope.
///
/// Reply is always the literal atom `yes`
/// (`global.erl::re_register_name/3` lines 519-528: the registrar `Fun`
/// unconditionally returns `yes`, with no `no` branch). Decoded by
/// [`crate::global::parse_re_register_name_reply`] to `()`.
///
/// Uses OTP's default conflict-resolution fun internally, same as
/// [`encode_register_name_call`] -- see the module docs for why no fun
/// crosses the wire.
///
/// Reference: `lib/kernel/src/global.erl::re_register_name/2` spec,
/// lines 503-506.
pub fn encode_re_register_name_call(name: Term, pid: Pid) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("re_register_name"),
        args: list2(name, Term::Pid(pid)),
        label: labels::RE_REGISTER_NAME,
    }
}

/// Encode a `global:set_lock(Id)` envelope (arity 1: `Nodes` defaults to
/// `[node() | nodes()]`, computed on the peer node executing the call).
///
/// Reply is `boolean()`: `true` once the lock is acquired. Arity 1
/// defaults `Retries` to `infinity`
/// (`global.erl::set_lock/1` lines 580-582 delegates to
/// `set_lock(Id, Nodes, infinity, 1)`), so in practice this call blocks
/// until the lock is acquired or the peer node goes down. Use
/// [`encode_set_lock_retries_call`] with [`LockRetries::Finite`] when the
/// caller needs a bounded or immediate attempt.
///
/// Reference: `lib/kernel/src/global.erl::set_lock/1` spec, lines 580-582.
pub fn encode_set_lock_call(id: LockId) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("set_lock"),
        args: list1(id.into_term()),
        label: labels::SET_LOCK_1,
    }
}

/// Encode a `global:set_lock(Id, Nodes)` envelope (arity 2: explicit node
/// set; `Retries` still defaults to `infinity`).
///
/// Same blocking caveat as [`encode_set_lock_call`]: `Retries` is not
/// exposed at this arity, so the call blocks until the lock is acquired or
/// the peer node goes down.
///
/// Reference: `lib/kernel/src/global.erl::set_lock/2` spec, lines 588-591.
pub fn encode_set_lock_nodes_call(id: LockId, nodes: Vec<NodeName>) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("set_lock"),
        args: list2(id.into_term(), node_list(nodes)),
        label: labels::SET_LOCK_2,
    }
}

/// Encode a `global:set_lock(Id, Nodes, Retries)` envelope.
///
/// `LockRetries::Finite(0)` performs one immediate acquisition attempt and
/// returns `false` if another requester holds the resource. Positive finite
/// values permit that many retries after the initial attempt;
/// [`LockRetries::Infinity`] waits until acquisition. The operation is
/// synchronous on the peer for every retry policy.
///
/// Reference: `lib/kernel/src/global.erl::set_lock/3` spec and
/// implementation, lines 626-648.
pub fn encode_set_lock_retries_call(
    id: LockId,
    nodes: Vec<NodeName>,
    retries: LockRetries,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("set_lock"),
        args: list3(
            id.into_term(),
            node_list(nodes),
            match retries {
                LockRetries::Finite(count) => nonneg_u64_to_term(count),
                LockRetries::Infinity => Term::Atom(Atom::known("infinity")),
            },
        ),
        label: labels::SET_LOCK_3,
    }
}

/// Encode a `global:del_lock(Id)` envelope (arity 1: `Nodes` defaults to
/// `[node() | nodes()]`).
///
/// Reply is always the literal atom `true`
/// (`global.erl::del_lock/2` lines 661-664). Decoded by
/// [`crate::global::parse_del_lock_reply`] to `()`.
///
/// Reference: `lib/kernel/src/global.erl::del_lock/1` spec, lines 652-653.
pub fn encode_del_lock_call(id: LockId) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("del_lock"),
        args: list1(id.into_term()),
        label: labels::DEL_LOCK_1,
    }
}

/// Encode a `global:del_lock(Id, Nodes)` envelope (arity 2: explicit node
/// set).
///
/// Reference: `lib/kernel/src/global.erl::del_lock/2` spec, lines 658-660
/// (body implementing the always-`true` reply at lines 661-664).
pub fn encode_del_lock_nodes_call(id: LockId, nodes: Vec<NodeName>) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("del_lock"),
        args: list2(id.into_term(), node_list(nodes)),
        label: labels::DEL_LOCK_2,
    }
}

/// Encode `global:sync()`.
pub fn encode_sync_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("sync"),
        args: Term::Nil,
        label: labels::SYNC_0,
    }
}

/// Encode `global:sync(Nodes)`.
pub fn encode_sync_nodes_call(nodes: Vec<NodeName>) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("sync"),
        args: list1(node_list(nodes)),
        label: labels::SYNC_1,
    }
}

/// Encode `global:disconnect()`.
pub fn encode_disconnect_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("disconnect"),
        args: Term::Nil,
        label: labels::DISCONNECT_0,
    }
}

/// Encode the undocumented `global:info()` diagnostic call.
pub fn encode_info_call() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("global"),
        function: Atom::known("info"),
        args: Term::Nil,
        label: labels::INFO_0,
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

fn nonneg_u64_to_term(n: u64) -> Term {
    if let Ok(value) = i32::try_from(n) {
        Term::Integer(value)
    } else {
        let mut digits = n.to_le_bytes().to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits,
        })
    }
}

/// Build a proper list of node-name atoms from `[node()]` per OTP's
/// `Nodes :: [node()]` type.
///
/// Consuming each `NodeName` moves its canonical atom directly into the
/// request term without revalidation or allocation.
fn node_list(nodes: Vec<NodeName>) -> Term {
    if nodes.is_empty() {
        return Term::Nil;
    }
    let elements = nodes
        .into_iter()
        .map(|node| Term::Atom(node.into()))
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}
