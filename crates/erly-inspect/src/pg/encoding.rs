//! ETF encoding for `pg` BIF RPC envelopes.
//!
//! One entry point per `pg` BIF:
//!
//! - [`encode_which_groups_call`] encodes `pg:which_groups(Scope)`
//! - [`encode_get_members_call`] encodes `pg:get_members(Scope, Group)`
//! - [`encode_get_local_members_call`] encodes `pg:get_local_members(Scope, Group)`
//! - [`encode_join_call`] encodes `pg:join(Scope, Group, Pids)`
//! - [`encode_leave_call`] encodes `pg:leave(Scope, Group, Pids)`
//!
//! All encoders always emit the explicit-scope form (`which_groups/1`,
//! `get_members/2`, `join/3`, ...). The no-scope shortcut
//! (`which_groups/0` etc.) is a BEAM-side convenience that adds no
//! expressive power on the wire; [`default_scope`] exposes the atom
//! `pg` so callers do not type the literal at every call site.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

pub use crate::deps::erly_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// The default-scope atom.
///
/// `pg:which_groups/0` and `pg:get_members/1` / `pg:get_local_members/1`
/// use the default scope `pg` (the module name) when no scope is supplied.
/// This helper centralises the atom so callers do not type the literal at
/// every call site.
///
/// Reference: `lib/kernel/src/pg.erl` line 180 (`?DEFAULT_SCOPE = ?MODULE`).
pub fn default_scope() -> Atom {
    Atom::known("pg")
}

/// Encode a `pg:which_groups(Scope)` envelope.
///
/// Reply is a list of arbitrary `Term` values (the group names). OTP returns
/// all rows from the ETS table regardless of member-list emptiness; in
/// multi-node clusters a remote node removing its last member can leave a
/// transiently-empty row until the next local update. The decoder passes
/// through the reply verbatim; callers that need a hard non-empty guarantee
/// should cross-check with `get_members`.
///
/// Reference: `lib/kernel/src/pg.erl::which_groups/1` spec, lines 403-413.
pub fn encode_which_groups_call(scope: Atom) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("pg"),
        function: Atom::known("which_groups"),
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
        module: Atom::known("pg"),
        function: Atom::known("get_members"),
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
        module: Atom::known("pg"),
        function: Atom::known("get_local_members"),
        args: list2(Term::Atom(scope), group),
        label: "pg:get_local_members",
    }
}

/// Encode a `pg:join(Scope, Group, Pids)` envelope.
///
/// Adds each pid in `pids` to `Group`. The BIF returns the atom `ok`. A
/// process may join a group multiple times and must then leave the same
/// number of times.
///
/// The pids are always encoded as a proper list. The iterator consumes owned
/// pids directly into that ETF list, so a single pid can use
/// `std::iter::once(pid)` without an intermediate vector. `pg:join/3` accepts
/// `pid() | [pid()]` and a one-element list is semantically identical to a
/// bare pid.
///
/// **The pids must be local to the node running the `pg` scope.** OTP's
/// `ensure_local` (`pg.erl` lines 657-669) raises `error({nolocal, Pid})`
/// for any pid whose `node(Pid)` is not the scope node. When this codec is
/// driven over RPC, that means the pids must live on the *peer* node; a
/// non-local pid surfaces as a `{badrpc, {'EXIT', {{nolocal, _}, _}}}`
/// envelope, decoded as [`crate::pg::PgError::BadRpc`]. Callers typically pass a
/// pid obtained from the peer itself (e.g. from `get_members` or a peer-side
/// spawn).
///
/// `Group` is an arbitrary `term()` per the OTP type definition
/// (`group() :: term()`).
///
/// Reference: `lib/kernel/src/pg.erl::join/3` spec, lines 235-238.
pub fn encode_join_call(
    scope: Atom,
    group: Term,
    pids: impl IntoIterator<Item = Pid>,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("pg"),
        function: Atom::known("join"),
        args: list3(Term::Atom(scope), group, pid_list(pids)),
        label: "pg:join/3",
    }
}

/// Encode a `pg:leave(Scope, Group, Pids)` envelope.
///
/// Removes each pid in `pids` from `Group`. The BIF returns `ok` when at
/// least one pid was a member (and was removed), or `not_joined` when none of
/// them were members; the decoder maps this to [`crate::pg::LeaveOutcome`].
///
/// The pids are always encoded as a proper list. The iterator consumes owned
/// pids directly into that ETF list without an intermediate pid vector.
///
/// **The pids must be local to the node running the `pg` scope**, same as
/// [`encode_join_call`] -- OTP's `ensure_local` (`pg.erl` lines 657-669)
/// raises `error({nolocal, Pid})` for a non-local pid, surfacing as
/// [`crate::pg::PgError::BadRpc`].
///
/// `Group` is an arbitrary `term()` per the OTP type definition.
///
/// Reference: `lib/kernel/src/pg.erl::leave/3` spec, lines 258-267.
pub fn encode_leave_call(
    scope: Atom,
    group: Term,
    pids: impl IntoIterator<Item = Pid>,
) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("pg"),
        function: Atom::known("leave"),
        args: list3(Term::Atom(scope), group, pid_list(pids)),
        label: "pg:leave/3",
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

/// Build a proper list of `Term::Pid` from owned pids.
fn pid_list(pids: impl IntoIterator<Item = Pid>) -> Term {
    let elements: Vec<_> = pids.into_iter().map(Term::Pid).collect();
    if elements.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}
