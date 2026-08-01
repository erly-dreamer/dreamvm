//! Stateful BIF dispatch table for the client-side `pg:*` read BIFs.
//!
//! Unlike the stateless `fn(&[Term]) -> Result<Term, Exception>` pointer tables
//! used by `dreamvm-bif-erlang`, the pg read BIFs are backed by a live network
//! connection and are therefore stateful. [`PgBifDispatch`] holds a
//! `Arc<PgScope>` and a `Arc<AtomTable>` and dispatches calls by BIF id.
//!
//! ## Client-side read BIFs
//!
//! | Id | OTP BIF | Arity |
//! |----|---------|-------|
//! | 0 | `pg:which_groups/1` | 1 |
//! | 1 | `pg:get_members/2` | 2 |
//! | 2 | `pg:get_local_members/2` | 2 |
//!
//! These send an async RPC to a remote peer's pg server. The mutating BIFs
//! (`join/3`, `leave/3`, `monitor_scope/1`, `monitor/2`, `demonitor/2`) and the
//! host-backed reads live in [`crate::host_dispatch`], since they need a local
//! `data_publisher` scope process rather than a remote RPC.
//!
//! ## Async bridge
//!
//! Each BIF is an async RPC: the underlying [`PgScope`] methods drive a network
//! round-trip over the distribution connection, and [`PgBifDispatch::dispatch`]
//! returns `Result<NativeOutcome, Exception>`. The RPC routes through the shared
//! `dreamvm_resources::native_trap::trap_future_with` seam (the trap-completion
//! and wake path also used by the socket and file BIFs):
//!
//! - On the in-scheduler path, the RPC runs on a spawned tokio task that stores
//!   its result and fires the completion wake, so an idle-parked scheduler
//!   resumes the process within one loop trip. The pid/group list is built at
//!   resume, in-slot, on the resuming process's `Region`, so the list cons
//!   spine is GC-reclaimable. A task that dies without a result surfaces
//!   `badarg`.
//! - On the off-slot path (unit tests, no scheduler slot), the future is driven
//!   synchronously via `block_on` and a `NativeOutcome::Return(result)` is
//!   returned, the same observable shape as a synchronous BIF.
//!
//! A `PgClientError` surfaces as a BEAM exception (`Err(Exception)`).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::Term;
use erly_erldist_tokio::AsyncAdapter;

use crate::error::PgBifError;
use crate::scope::PgScope;
use crate::term_conv::{
    dream_to_etf_group_for_read, etf_groups_to_dream_list, etf_pids_to_dream_list,
    extract_scope_atom, scope_atom_opt,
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

/// Stateful BIF dispatch table for the client-side `pg:*` read BIFs.
///
/// Holds the live [`PgScope<A>`] (the connection to a remote peer's pg server)
/// and the `AtomTable` (for interning atom group names in results).
///
/// Generic over `A: AsyncAdapter` so tests can inject a `MockAsyncAdapter`
/// without a live peer. Production code uses the type alias
/// [`PgBifDispatchProd`].
///
/// Construct once at VM startup with [`PgBifDispatch::new`] after the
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

    /// Look up a client-side pg read BIF by MFA.
    ///
    /// Returns `Some(PgBifId)` for the three read-only BIFs
    /// (`which_groups/1`, `get_members/2`, `get_local_members/2`). Returns
    /// `None` for the mutating BIFs (`join`, `leave`, `monitor`,
    /// `monitor_scope`, `demonitor`) and any other unknown MFA; those route
    /// to the host dispatch in [`crate::host_dispatch`].
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<PgBifId> {
        match (module, function, arity) {
            ("pg", "which_groups", 1) => Some(PgBifId::WHICH_GROUPS),
            ("pg", "get_members", 2) => Some(PgBifId::GET_MEMBERS),
            ("pg", "get_local_members", 2) => Some(PgBifId::GET_LOCAL_MEMBERS),
            _ => None,
        }
    }

    /// Dispatch a client-side pg read BIF call by id.
    ///
    /// `args` must have the arity registered for `id` (enforced by
    /// `debug_assert`). Argument-validation errors (a non-atom `Scope` to
    /// `which_groups/1`, an unsupported group shape) are raised synchronously
    /// as `Err(Exception)` before the async RPC fires. The RPC itself is
    /// driven asynchronously: the BIF returns `Ok(NativeOutcome::Trap(future))`
    /// and the scheduler polls the future, or in off-slot contexts (unit
    /// tests) it falls back to synchronous execution inside the BIF body.
    ///
    /// # Errors
    ///
    /// Returns `Err(Exception)` for synchronous argument-validation failures.
    /// async RPC failures surface through the trap outcome's `Err` arm as a
    /// BEAM exception (`badarg` for a stopped/unknown scope, `{pg_error, Msg}`
    /// for a connection failure).
    ///
    /// # Panics
    ///
    /// Never panics in practice: the fallback `undef` arm interns the fixed
    /// short ASCII literal `"undef"`, which `Atom::from_utf8` always accepts
    /// (it only fails on invalid UTF-8 or a decode over 255 codepoints).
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
    /// Error behaviour matches OTP `pg:which_groups/1`:
    /// - A non-atom `Scope` misses the `when is_atom(Scope)` clause guard and
    ///   raises `error:function_clause` (synchronous, before the async RPC).
    /// - A stopped or unknown scope raises `error:badarg` asynchronously (via
    ///   the trap future's `Err` arm on the in-scheduler path, or directly on
    ///   the off-slot / test path).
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

        // Split the RPC from the group-list BUILD (#53): the async round-trip
        // yields raw ETF groups, and `etf_groups_to_dream_list`'s cons spine is
        // built in the `build` closure -- which the shared helper runs at resume,
        // in-slot, on the resuming process's `Region` -- so the list is
        // GC-reclaimable rather than off-slot immortal `Box`-RAII.
        dreamvm_resources::native_trap::trap_future_with(
            async move { scope.which_groups(scope_atom).await },
            move |res| {
                res.map_err(|e| PgBifError::Client(e).into_exception())
                    .and_then(|groups| {
                        etf_groups_to_dream_list(groups, &atom_table)
                            .map_err(|e| e.into_exception())
                    })
            },
            pg_badarg_dead,
        )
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
    /// which the surrounding `try`/`catch` swallows to `[]`.
    fn bif_get_members(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_members/2 needs exactly 2 args");
        // No `is_atom(Scope)` guard in OTP: a non-atom Scope yields `[]`.
        let Some(scope_atom) = scope_atom_opt(&args[0]) else {
            return Ok(NativeOutcome::Return(Term::nil()));
        };
        // An unencodable group has no members; OTP's guard-free `try`/`catch`
        // answers `[]` for every argument shape (`dream_to_etf_group_for_read`).
        let Some(group_etf) = dream_to_etf_group_for_read(&args[1]) else {
            return Ok(NativeOutcome::Return(Term::nil()));
        };

        let scope = Arc::clone(&self.scope);

        // Split the RPC from pid-list construction: `etf_pids_to_dream_list`'s
        // cons spine is built in-slot at resume (see `bif_which_groups`).
        dreamvm_resources::native_trap::trap_future_with(
            async move { scope.get_members(scope_atom, group_etf).await },
            move |res| {
                res.map(etf_pids_to_dream_list)
                    .map_err(|e| PgBifError::Client(e).into_exception())
            },
            pg_badarg_dead,
        )
    }

    // -----------------------------------------------------------------------
    // pg:get_local_members/2
    // -----------------------------------------------------------------------

    /// `pg:get_local_members(Scope, Group) -> [pid()]`
    ///
    /// Returns the pids on the peer node only that are members of `Group`.
    /// Returns `[]` for unknown groups, an unknown/stopped scope, and a
    /// non-atom `Scope`, the same guard-free `try`/`catch` shape as
    /// `get_members/2`.
    fn bif_get_local_members(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_local_members/2 needs exactly 2 args");
        // No `is_atom(Scope)` guard in OTP: a non-atom Scope yields `[]`.
        let Some(scope_atom) = scope_atom_opt(&args[0]) else {
            return Ok(NativeOutcome::Return(Term::nil()));
        };
        // An unencodable group has no members; OTP's guard-free `try`/`catch`
        // answers `[]` for every argument shape (`dream_to_etf_group_for_read`).
        let Some(group_etf) = dream_to_etf_group_for_read(&args[1]) else {
            return Ok(NativeOutcome::Return(Term::nil()));
        };

        let scope = Arc::clone(&self.scope);

        // Split the RPC from pid-list construction so consing happens in-slot
        // at resume.
        dreamvm_resources::native_trap::trap_future_with(
            async move { scope.get_local_members(scope_atom, group_etf).await },
            move |res| {
                res.map(etf_pids_to_dream_list)
                    .map_err(|e| PgBifError::Client(e).into_exception())
            },
            pg_badarg_dead,
        )
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// The `dead` arm for pg RPC traps handed to
/// `dreamvm_resources::native_trap::trap_future_with`: a spawned task that ends
/// without filling its result slot (panic or abort) surfaces `badarg` rather
/// than leaking a wedged process.
///
/// The RPC itself is driven through the shared trap seam, which owns the
/// store-before-wake slot, the completion wake (prompt resume off an idle
/// park), the off-slot `block_on` fallback, and the badarg-without-runtime
/// arm; the pid/group list build runs in-slot at resume.
fn pg_badarg_dead() -> Result<Term, Exception> {
    Err(Exception::badarg_no_interner())
}
