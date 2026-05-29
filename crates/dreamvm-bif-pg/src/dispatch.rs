//! `PgBifDispatch` -- stateful BIF dispatch table for `pg:*` BIFs.
//!
//! Unlike the stateless `BifFn = fn(&[Term]) -> Result<Term, Exception>`
//! pointer tables used by `dreamvm-bif-erlang` and `dreamvm-bif-crypto`, the
//! pg BIFs are backed by a live network connection and are therefore stateful.
//! `PgBifDispatch` holds an `Arc<PgScope>` and an `Arc<AtomTable>` and
//! dispatches calls by BIF id.
//!
//! ## BIFs shipped at v0.4 C3 (client-side read-only)
//!
//! | Id | OTP BIF | Arity |
//! |----|---------|-------|
//! | 0 | `pg:which_groups/1` | 1 |
//! | 1 | `pg:get_members/2` | 2 |
//! | 2 | `pg:get_local_members/2` | 2 |
//!
//! ## Deferred (v0.5 host-side pg)
//!
//! `pg:join/3`, `pg:leave/3`, `pg:monitor/2`, `pg:demonitor/2` require a
//! local pg scope process (`data_publisher` server) on the DREAM node.
//! OTP's `join/3` calls `ensure_local(PidOrPids)` -- it only accepts pids
//! local to the calling node -- and then dispatches to the local scope server
//! via `data_publisher:update/2` (`pg.erl` lines 236-238). This is a local
//! operation, not an RPC to the remote host. Implementing it requires DREAM
//! to host a pg scope process, which is the v0.5 host-side scope work.
//!
//! The `monitor_scope/1` and `monitor/2` BIFs subscribe the calling process
//! to the local `data_publisher`'s subscription mechanism and receive async
//! `{Ref, join|leave, Group, Pids}` messages via the local mailbox. Same
//! dependency on the local scope process.
//!
//! ## Sync<->async bridge
//!
//! BIF dispatch is synchronous at v0.4 (the interpreter calls BIF functions
//! directly). `PgBifDispatch::dispatch` uses `PgScope::block_on` (which
//! calls `Handle::block_on`) to run each pg query to completion. This works
//! correctly from non-async context. If the DREAM scheduler moves inside a
//! full tokio executor in a future milestone, the bridge point is here.
//!
//! OTP references:
//! - `pg:which_groups/1`: `lib/kernel/src/pg.erl` lines 406-413.
//! - `pg:get_members/2`: `lib/kernel/src/pg.erl` lines 357-375.
//! - `pg:get_local_members/2`: `lib/kernel/src/pg.erl` lines 380-398.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_error::Exception;
use dreamvm_term::Term;
use erly_erldist_tokio::AsyncAdapter;

use crate::error::PgBifError;
use crate::scope::PgScope;
use crate::term_conv::{
    dream_to_etf_group, etf_groups_to_dream_list, etf_pids_to_dream_list, extract_scope_atom,
    scope_atom_opt,
};

// ---------------------------------------------------------------------------
// PgBifId
// ---------------------------------------------------------------------------

/// A handle to one pg BIF entry, issued by `PgBifDispatch::lookup`.
///
/// Opaque to callers; passed back to `dispatch` to invoke the BIF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgBifId(u8);

impl PgBifId {
    const WHICH_GROUPS: Self = Self(0);
    const GET_MEMBERS: Self = Self(1);
    const GET_LOCAL_MEMBERS: Self = Self(2);
}

// ---------------------------------------------------------------------------
// PgBifDispatch
// ---------------------------------------------------------------------------

/// Stateful BIF dispatch table for `pg:*`.
///
/// Holds the live `PgScope<A>` (the connection to the remote C BEAM pg host)
/// and the `AtomTable` (for interning atom group names in results).
///
/// Generic over `A: AsyncAdapter` so tests can inject a `MockAsyncAdapter`
/// without a live C BEAM peer. Production code uses the type alias
/// `PgBifDispatchProd`.
///
/// Construct once at VM startup with `PgBifDispatch::new` after the
/// distribution connection is established.
pub struct PgBifDispatch<A: AsyncAdapter + Send + 'static> {
    scope: Arc<PgScope<A>>,
    atom_table: Arc<AtomTable>,
}

/// Production alias: dispatch backed by the real tokio distribution connection.
pub type PgBifDispatchProd = PgBifDispatch<erly_erldist_tokio::DistConnection>;

impl<A: AsyncAdapter + Send + 'static> PgBifDispatch<A> {
    /// Construct a dispatch table wrapping the given scope and atom table.
    pub fn new(scope: Arc<PgScope<A>>, atom_table: Arc<AtomTable>) -> Self {
        Self { scope, atom_table }
    }

    /// Look up a pg BIF by MFA.
    ///
    /// Returns `Some(PgBifId)` for the three read-only pg BIFs shipped at
    /// v0.4. Returns `None` for `join`, `leave`, `monitor`, `demonitor`, and
    /// any other unknown MFA (those defer to v0.5 host-side pg or are not in
    /// scope).
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<PgBifId> {
        match (module, function, arity) {
            ("pg", "which_groups", 1) => Some(PgBifId::WHICH_GROUPS),
            ("pg", "get_members", 2) => Some(PgBifId::GET_MEMBERS),
            ("pg", "get_local_members", 2) => Some(PgBifId::GET_LOCAL_MEMBERS),
            _ => None,
        }
    }

    /// Dispatch a pg BIF call by id.
    ///
    /// `args` must have the arity registered for `id` (enforced by
    /// `debug_assert`). Returns the BIF result or an `Exception` on failure.
    ///
    /// Runs the underlying async pg query synchronously via
    /// `PgScope::block_on`.
    pub fn dispatch(&self, id: PgBifId, args: &[Term]) -> Result<Term, Exception> {
        match id {
            PgBifId::WHICH_GROUPS => self.bif_which_groups(args),
            PgBifId::GET_MEMBERS => self.bif_get_members(args),
            PgBifId::GET_LOCAL_MEMBERS => self.bif_get_local_members(args),
            _ => Err(Exception::error(Term(dreamvm_term::Repr::Atom(
                dreamvm_term::AtomIndex::pack(
                    erly_symbols::Atom::from_utf8(b"undef").unwrap(),
                    0,
                    0,
                ),
            )))),
        }
    }

    // -----------------------------------------------------------------------
    // pg:which_groups/1
    // -----------------------------------------------------------------------

    /// `pg:which_groups(Scope) -> [group()]`
    ///
    /// Returns the list of non-empty group names known to `Scope`.
    ///
    /// Error behaviour inherited from OTP (`lib/kernel/src/pg.erl` line 412):
    /// - A non-atom `Scope` misses the `when is_atom(Scope)` clause guard and
    ///   raises `error:function_clause`.
    /// - An atom `Scope` naming an unknown/stopped scope makes `ets:match`
    ///   raise `error:badarg` (no `try`/`catch` at lines 412-413). On the RPC
    ///   path this arrives as `{badrpc, {'EXIT', {badarg, _}}}`, which
    ///   `PgBifError::into_exception` unwraps back to `error:badarg`.
    ///
    /// OTP reference: `lib/kernel/src/pg.erl` which_groups/1 lines 406-413.
    fn bif_which_groups(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 1, "pg:which_groups/1 needs exactly 1 arg");
        let scope_atom = extract_scope_atom(&args[0]).map_err(|e| {
            // which_groups/1 has a `when is_atom(Scope)` clause guard, so a
            // non-atom Scope is a function_clause error, not badarg.
            match e {
                PgBifError::ScopeNotAtom => PgBifError::ScopeNotAtomFunctionClause.into_exception(),
                other => other.into_exception(),
            }
        })?;

        let groups = self
            .scope
            .block_on(self.scope.which_groups(scope_atom))
            .map_err(|e| PgBifError::Client(e).into_exception())?;

        etf_groups_to_dream_list(groups, &self.atom_table).map_err(PgBifError::into_exception)
    }

    // -----------------------------------------------------------------------
    // pg:get_members/2
    // -----------------------------------------------------------------------

    /// `pg:get_members(Scope, Group) -> [pid()]`
    ///
    /// Returns all pids across the cluster that are members of `Group` in
    /// `Scope`. Returns `[]` for unknown groups and for an unknown/stopped
    /// scope. A non-atom `Scope` also returns `[]`: `get_members/2` has no
    /// `is_atom` guard, so OTP's `ets:lookup_element` raises `error:badarg`
    /// which the surrounding `try`/`catch` swallows to `[]`
    /// (`lib/kernel/src/pg.erl` lines 369-375).
    ///
    /// OTP reference: `lib/kernel/src/pg.erl` get_members/2 lines 357-375.
    fn bif_get_members(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_members/2 needs exactly 2 args");
        // No `is_atom(Scope)` guard in OTP: a non-atom Scope yields `[]`.
        let Some(scope_atom) = scope_atom_opt(&args[0]) else {
            return Ok(Term(dreamvm_term::Repr::Nil));
        };
        let group_etf = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;

        let pids = self
            .scope
            .block_on(self.scope.get_members(scope_atom, group_etf))
            .map_err(|e| PgBifError::Client(e).into_exception())?;

        Ok(etf_pids_to_dream_list(pids))
    }

    // -----------------------------------------------------------------------
    // pg:get_local_members/2
    // -----------------------------------------------------------------------

    /// `pg:get_local_members(Scope, Group) -> [pid()]`
    ///
    /// Returns the pids on the peer node only that are members of `Group`.
    /// Returns `[]` for unknown groups, an unknown/stopped scope, and a
    /// non-atom `Scope` -- same guard-free `try`/`catch` shape as
    /// `get_members/2` (`lib/kernel/src/pg.erl` lines 392-398).
    ///
    /// OTP reference: `lib/kernel/src/pg.erl` get_local_members/2 lines 380-398.
    fn bif_get_local_members(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_local_members/2 needs exactly 2 args");
        // No `is_atom(Scope)` guard in OTP: a non-atom Scope yields `[]`.
        let Some(scope_atom) = scope_atom_opt(&args[0]) else {
            return Ok(Term(dreamvm_term::Repr::Nil));
        };
        let group_etf = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;

        let pids = self
            .scope
            .block_on(self.scope.get_local_members(scope_atom, group_etf))
            .map_err(|e| PgBifError::Client(e).into_exception())?;

        Ok(etf_pids_to_dream_list(pids))
    }
}
