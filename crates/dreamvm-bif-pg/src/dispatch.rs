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
//! ## Host-side BIFs (v0.5 C7) -- in [`crate::host_dispatch`]
//!
//! `pg:join/3`, `pg:leave/3`, `pg:monitor_scope/1`, `pg:monitor/2`,
//! `pg:demonitor/2` require a *local* pg scope process (`data_publisher`
//! server) on the DREAM node -- OTP's `join/3` calls `ensure_local(PidOrPids)`
//! (local pids only) and dispatches to the local scope server
//! (`pg.erl` lines 235-241). That local scope is exactly what
//! `dreamvm-host-runtime` provides at v0.5 C6, so these BIFs ship at C7 in
//! [`crate::host_dispatch::PgHostBifDispatch`] (host-backed, kept separate from
//! this client dispatch). This module remains the v0.4 *client* surface
//! (read-only RPC to a remote C BEAM pg host).
//!
//! ## Async bridge (K1 trap_io)
//!
//! Each pg BIF is a genuine async RPC -- the underlying `PgScope` methods
//! drive a real network round-trip over the distribution connection.
//! `PgBifDispatch::dispatch` uses [`dreamvm_bif_inet::trap_io`] (the shared K1
//! blocking-I/O trap helper) for each BIF:
//!
//! - On the in-scheduler path (`current_pid()` is set), `trap_io` spawns a
//!   tokio task, arms the result channel, and parks the caller. The scheduler
//!   drains the channel and resumes the caller with the RPC result.
//! - On the off-slot path (unit tests, no scheduler slot), `trap_io` falls back
//!   to synchronous `block_on` -- matching the v0.4 semantics.
//!
//! **Error-path note (dead BIFs).** These three BIFs are NOT in
//! `build_bif_table()` at v0.5 (the daemon auto-loads the real `pg.beam`
//! instead). The dispatch wiring exists for future revival. Because the
//! `TrapResult` type is `Term` (the trap substrate delivers a plain term at
//! resume, not an exception), RPC failures are encoded as the error-term that
//! the exception would have carried -- `{pg_error, <<"message">>}` for genuine
//! connection failures, `badarg` for a stopped scope. When these BIFs are
//! revived for in-scheduler use, the trap substrate will need exception
//! injection to fully reproduce OTP `pg` error semantics; that is a future
//! substrate task (substrate-cleanup-02).
//!
//! OTP references:
//! - `pg:which_groups/1`: `lib/kernel/src/pg.erl` lines 406-413.
//! - `pg:get_members/2`: `lib/kernel/src/pg.erl` lines 357-375.
//! - `pg:get_local_members/2`: `lib/kernel/src/pg.erl` lines 380-398.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_inet::trap_io;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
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
    /// Argument-validation errors (non-atom Scope etc.) are raised
    /// synchronously before the async RPC. The RPC itself is driven via
    /// `trap_io` (K1 trap-and-resume substrate).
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
    ///   raises `error:function_clause` (synchronous, before the async RPC).
    /// - A stopped or unknown scope makes `ets:match` raise `error:badarg`; on
    ///   the RPC path this arrives as `{badrpc, {'EXIT', {badarg, _}}}`, which
    ///   `PgBifError::into_exception` unwraps back to `error:badarg`. Because
    ///   the trap substrate delivers a plain term (not an exception), this
    ///   surfaces as the `badarg` atom term on the in-scheduler path.
    ///
    /// OTP reference: `lib/kernel/src/pg.erl` which_groups/1 lines 406-413.
    fn bif_which_groups(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 1, "pg:which_groups/1 needs exactly 1 arg");
        // Argument validation is synchronous: a non-atom Scope raises
        // function_clause before the async RPC fires (OTP clause guard
        // `when is_atom(Scope)`, pg.erl line 412).
        let scope_atom = extract_scope_atom(&args[0]).map_err(|e| match e {
            PgBifError::ScopeNotAtom => PgBifError::ScopeNotAtomFunctionClause.into_exception(),
            other => other.into_exception(),
        })?;

        let scope = Arc::clone(&self.scope);
        let atom_table = Arc::clone(&self.atom_table);

        // K1: trap the async RPC. On the in-scheduler path this parks the
        // caller and resumes it with the result term. On the off-slot path
        // (unit tests) it falls back to synchronous block_on.
        //
        // Error encoding: if the RPC fails, the future produces the error
        // term (badarg atom or {pg_error, ...}) rather than raising -- the
        // trap substrate delivers plain terms, not exceptions. These BIFs are
        // dead in production (pg.beam is auto-loaded), so this deviation from
        // the synchronous-raise behaviour is a documented non-issue until the
        // trap substrate gains exception injection (substrate-cleanup-02).
        trap_io(async move {
            match scope.which_groups(scope_atom).await {
                Ok(groups) => etf_groups_to_dream_list(groups, &atom_table)
                    .unwrap_or_else(pg_bif_error_to_term),
                Err(e) => pg_bif_error_to_term(PgBifError::Client(e)),
            }
        })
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
            return Ok(Term(Repr::Nil));
        };
        let group_etf = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;

        let scope = Arc::clone(&self.scope);

        trap_io(async move {
            match scope.get_members(scope_atom, group_etf).await {
                Ok(pids) => etf_pids_to_dream_list(pids),
                Err(e) => pg_bif_error_to_term(PgBifError::Client(e)),
            }
        })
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
            return Ok(Term(Repr::Nil));
        };
        let group_etf = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;

        let scope = Arc::clone(&self.scope);

        trap_io(async move {
            match scope.get_local_members(scope_atom, group_etf).await {
                Ok(pids) => etf_pids_to_dream_list(pids),
                Err(e) => pg_bif_error_to_term(PgBifError::Client(e)),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// Convert a `PgBifError` to the error-term the corresponding exception would
/// carry, for use as the `TrapResult` when an async pg RPC fails.
///
/// The trap substrate delivers plain terms (not exceptions); this encodes the
/// error value without the exception wrapper. The shapes match what
/// `PgBifError::into_exception()` builds:
/// - `Client({badrpc, {'EXIT', {badarg, _}}})` -> `badarg` atom
/// - other `Client(e)` -> `{pg_error, <<"message">>}`
/// - `AtomTableFull` | `UnsupportedGroupShape` -> `badarg` atom
///
/// See the module doc for why the error path deviates from synchronous raise.
fn pg_bif_error_to_term(e: PgBifError) -> Term {
    use erly_pg_tokio::PgClientError;
    use std::sync::OnceLock;

    let atom = |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("static error atom"));

    match e {
        PgBifError::Client(PgClientError::BadRpc { reason, .. })
            if crate::error::rpc_exit_reason_is_badarg_pub(&reason) =>
        {
            atom(b"badarg")
        }
        PgBifError::Client(client_err) => {
            // {pg_error, <<"message">>}
            static PG_ERROR_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
            let tag_atom = PG_ERROR_ATOM
                .get_or_init(|| {
                    erly_symbols::Atom::from_utf8(b"pg_error")
                        .expect("pg_error is a valid ASCII atom")
                })
                .clone();
            let tag = Term::atom(tag_atom);
            let msg = Term(Repr::Binary(client_err.to_string().into_bytes()));
            Term(Repr::Tuple(vec![tag, msg]))
        }
        PgBifError::ScopeNotAtom
        | PgBifError::ScopeNotAtomFunctionClause
        | PgBifError::UnsupportedGroupShape(_)
        | PgBifError::AtomTableFull
        | PgBifError::PidOrPidsGuardMiss
        | PgBifError::NotLocal(_)
        | PgBifError::NotAPid
        | PgBifError::NotARef
        | PgBifError::Host(_) => atom(b"badarg"),
    }
}

// Pub re-export for the inline helper needed by pg_bif_error_to_term.
// `rpc_exit_reason_is_badarg` is private to error.rs; we need a pub alias
// accessible within this crate. This is the only callsite outside error.rs.
