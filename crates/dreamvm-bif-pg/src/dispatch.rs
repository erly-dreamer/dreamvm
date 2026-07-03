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
//! ## Async bridge (chunk 5.5: NativeOutcome::Trap)
//!
//! Each pg BIF is a genuine async RPC -- the underlying `PgScope` methods
//! drive a real network round-trip over the distribution connection.
//! `PgBifDispatch::dispatch` returns `Result<NativeOutcome, Exception>`:
//!
//! - On the in-scheduler path (`owning_pid_attribution()` is set), each BIF
//!   spawns a tokio task that drives the async work and sends its
//!   `Result<Term, Exception>` over a `tokio::sync::oneshot` channel.
//!   `NativeOutcome::Trap(Box::pin(receiver_future))` is returned; the scheduler
//!   installs the future on `Process.pending_trap`, parks the caller, and polls
//!   the receiver with a noop waker each slot. The receiver is already-ready by
//!   the time the scheduler polls it because the tokio runtime drives the task
//!   between scheduler slots (Q1 in the design doc).
//! - On the off-slot path (unit tests, no scheduler slot), the future is driven
//!   synchronously via `block_on` and `NativeOutcome::Return(result)` is returned --
//!   the same observable shape as a synchronous BIF from the test's perspective.
//!
//! **Error path.** `PgClientError` now surfaces as a real BEAM exception
//! (`Err(Exception)`) rather than a term-encoded workaround. The
//! `pg_bif_error_to_term` helper is deleted (substrate-cleanup-02 resolved).
//!
//! OTP references:
//! - `pg:which_groups/1`: `lib/kernel/src/pg.erl` lines 406-413.
//! - `pg:get_members/2`: `lib/kernel/src/pg.erl` lines 357-375.
//! - `pg:get_local_members/2`: `lib/kernel/src/pg.erl` lines 380-398.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::async_bif;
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
    /// `debug_assert`). Returns `Ok(NativeOutcome)` on success or `Err(Exception)`
    /// on synchronous failure (bad arguments).
    ///
    /// Argument-validation errors (non-atom Scope etc.) are raised
    /// synchronously as `Err(Exception)` before the async RPC fires.
    /// The RPC itself is driven asynchronously: the BIF returns
    /// `Ok(NativeOutcome::Trap(future))` and the scheduler polls the future
    /// (chunk 4 per-process pending_trap path) or, in off-slot contexts (unit
    /// tests), falls back to synchronous execution inside the BIF body.
    pub fn dispatch(&self, id: PgBifId, args: &[Term]) -> Result<NativeOutcome, Exception> {
        match id {
            PgBifId::WHICH_GROUPS => self.bif_which_groups(args),
            PgBifId::GET_MEMBERS => self.bif_get_members(args),
            PgBifId::GET_LOCAL_MEMBERS => self.bif_get_local_members(args),
            _ => Err(Exception::error(Term::atom_indexed(
                dreamvm_term::AtomIndex::pack(
                    erly_symbols::Atom::from_utf8(b"undef").unwrap(),
                    0,
                    0,
                ),
            ))),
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
    /// - A stopped or unknown scope raises `error:badarg` asynchronously (via
    ///   the trap future's `Err` arm on the in-scheduler path, or directly on
    ///   the off-slot / test path).
    ///
    /// OTP reference: `lib/kernel/src/pg.erl` which_groups/1 lines 406-413.
    fn bif_which_groups(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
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

        pg_trap_async(async move {
            scope
                .which_groups(scope_atom)
                .await
                .map_err(|e| PgBifError::Client(e).into_exception())
                .and_then(|groups| {
                    etf_groups_to_dream_list(groups, &atom_table).map_err(|e| e.into_exception())
                })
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
    fn bif_get_members(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_members/2 needs exactly 2 args");
        // No `is_atom(Scope)` guard in OTP: a non-atom Scope yields `[]`.
        let Some(scope_atom) = scope_atom_opt(&args[0]) else {
            return Ok(NativeOutcome::Return(Term::nil()));
        };
        let group_etf = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;

        let scope = Arc::clone(&self.scope);

        pg_trap_async(async move {
            scope
                .get_members(scope_atom, group_etf)
                .await
                .map(etf_pids_to_dream_list)
                .map_err(|e| PgBifError::Client(e).into_exception())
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
    fn bif_get_local_members(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_local_members/2 needs exactly 2 args");
        // No `is_atom(Scope)` guard in OTP: a non-atom Scope yields `[]`.
        let Some(scope_atom) = scope_atom_opt(&args[0]) else {
            return Ok(NativeOutcome::Return(Term::nil()));
        };
        let group_etf = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;

        let scope = Arc::clone(&self.scope);

        pg_trap_async(async move {
            scope
                .get_local_members(scope_atom, group_etf)
                .await
                .map(etf_pids_to_dream_list)
                .map_err(|e| PgBifError::Client(e).into_exception())
        })
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// Drive a pg async-RPC future as a `NativeOutcome::Trap`.
///
/// `fut` resolves to `Result<Term, Exception>`: `Ok(term)` is placed in the
/// resumed process's `X[0]`; `Err(exc)` injects an exception at resume (the
/// per-process `pending_trap` path -- chunk 4).
///
/// ## In-scheduler path
///
/// When `owning_pid_attribution()` returns `Some(_)` (a scheduler slot is
/// active), the function:
/// 1. Spawns the future on the tokio runtime as a task.
/// 2. Wraps the `JoinHandle` in a `Box<dyn Future>` that maps the join result
///    to `Result<Term, Exception>`.
/// 3. Returns `Ok(NativeOutcome::Trap(future))` so the dispatcher installs it on
///    `Process.pending_trap` and parks the caller.
///
/// The scheduler's `resume_completed_traps` polls the future with a noop waker
/// on each iteration. The `JoinHandle` is ready as soon as the spawned task
/// finishes; the noop waker is sufficient because the tokio runtime drives the
/// task between scheduler slots and the future is already-ready by the time the
/// scheduler polls it (Q1 from the trap-state-on-process design doc).
///
/// ## Off-slot path (unit tests)
///
/// When no scheduler slot is active, the future is driven synchronously via
/// `block_on`. `NativeOutcome::Return(result)` or `Err(exception)` is returned
/// directly. This preserves the off-slot test ergonomics without requiring the
/// test to set up a scheduler.
fn pg_trap_async<F>(fut: F) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = Result<Term, Exception>> + Send + 'static,
{
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(_) => {
            // No tokio runtime -- cannot drive the async work at all.
            return Err(Exception::badarg_no_interner());
        }
    };

    if async_bif::owning_pid_attribution().is_some() {
        // In-scheduler slot: spawn the task and return a Trap future wrapping
        // the JoinHandle. The scheduler polls it with a noop waker; the handle
        // is already-ready by then because tokio runs the task between slots.
        let join_handle = handle.spawn(fut);
        let trap_future: Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>> =
            Box::pin(async move {
                match join_handle.await {
                    Ok(result) => result,
                    Err(_join_err) => {
                        // Spawned task panicked or was cancelled. Surface as
                        // badarg rather than leaking a wedged process.
                        Err(Exception::badarg_no_interner())
                    }
                }
            });
        Ok(NativeOutcome::Trap(trap_future))
    } else {
        // Off-slot (unit test / HO-BIF re-entry): drive synchronously.
        match handle.block_on(fut) {
            Ok(term) => Ok(NativeOutcome::Return(term)),
            Err(exc) => Err(exc),
        }
    }
}
