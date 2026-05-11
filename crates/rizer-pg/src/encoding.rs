//! ETF encoding for `pg` BIF RPC envelopes.
//!
//! One entry point per public `PgLive` method:
//!
//! - [`encode_which_groups_call`] -- `pg:which_groups(Scope)`
//! - [`encode_get_members_call`] -- `pg:get_members(Scope, Group)`
//! - [`encode_get_local_members_call`] -- `pg:get_local_members(Scope, Group)`
//!
//! All three always encode the explicit-scope (arity-2 / arity-1) form.
//! The no-scope shortcut (`which_groups/0` etc.) is a BEAM-side convenience
//! that adds no expressive power on the wire; [`default_scope`] exposes the
//! atom `pg` so consumers do not type the literal at every call site.

use rizer_etf::Term;
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// Per-call envelope ready to feed to `rizer_rpc::Rpc::call`.
#[derive(Debug, Clone)]
pub struct RpcEnvelope {
    /// Module name (`pg`).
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

/// The default-scope atom.
///
/// `pg:which_groups/0` and `pg:get_members/1` / `pg:get_local_members/1`
/// use the default scope `pg` (the module name) when no scope is supplied.
/// This helper centralises the atom so consumers do not type the literal at
/// every call site.
///
/// Reference: `lib/kernel/src/pg.erl` line 180 (`?DEFAULT_SCOPE = ?MODULE`).
pub fn default_scope() -> Atom {
    known_atom("pg")
}

/// Encode a `pg:which_groups(Scope)` envelope.
///
/// Reply is a list of arbitrary `Term` values (the group names). OTP
/// guarantees only non-empty groups appear in the reply.
///
/// Reference: `lib/kernel/src/pg.erl::which_groups/1` spec, lines 403-413.
pub fn encode_which_groups_call(scope: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("pg"),
        function: known_atom("which_groups"),
        args: list1(Term::Atom(scope)),
        label: "pg:which_groups",
    }
}

/// Encode a `pg:get_members(Scope, Group)` envelope.
///
/// Reply is a list of pids across the cluster for the group. Returns `[]`
/// for unknown groups or when the scope table does not exist.
///
/// `Group` is an arbitrary `term()` per the OTP type definition
/// (`group() :: term()`); callers that know their groups are atoms can
/// pass `Term::Atom(...)` directly.
///
/// Reference: `lib/kernel/src/pg.erl::get_members/2` spec, lines 357-375.
pub fn encode_get_members_call(scope: Atom, group: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("pg"),
        function: known_atom("get_members"),
        args: list2(Term::Atom(scope), group),
        label: "pg:get_members",
    }
}

/// Encode a `pg:get_local_members(Scope, Group)` envelope.
///
/// Reply is a list of pids running on the peer node for the group. Returns
/// `[]` for unknown groups or when the scope table does not exist.
///
/// `Group` is an arbitrary `term()` per the OTP type definition
/// (`group() :: term()`).
///
/// Reference: `lib/kernel/src/pg.erl::get_local_members/2` spec, lines 380-398.
pub fn encode_get_local_members_call(scope: Atom, group: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("pg"),
        function: known_atom("get_local_members"),
        args: list2(Term::Atom(scope), group),
        label: "pg:get_local_members",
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
pub(crate) fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
