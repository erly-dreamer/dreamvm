//! Host-side `pg:*` BIF dispatch, backed by the local process-group host.
//!
//! Where [`crate::dispatch::PgBifDispatch`] is the *client* surface (read-only
//! RPC to a remote peer's pg server), this is the *host* surface: DREAM runs a
//! local pg scope server (the supervised task behind a [`PgHostHandle`]), so the
//! BIFs OTP keeps local become implementable. That covers the mutating BIFs
//! `join/3`, `leave/3`, `monitor_scope/1`, `monitor/2`, `demonitor/2`, plus the
//! read BIFs (`get_members/2`, `get_local_members/2`, `which_groups/1`) served
//! from the host's *merged overlay* (local members plus every connected peer's
//! contribution), which is what OTP's `get_members` returns.
//!
//! ## Why a separate dispatch from `PgBifDispatch`
//!
//! [`crate::dispatch::PgBifDispatch`] is generic over an `AsyncAdapter` (the
//! client connection) and stateless beyond that connection. The host BIFs are
//! backed by the [`PgHostHandle`] command channel, a different backend with no
//! adapter generic. Keeping them in their own struct avoids threading an
//! unrelated generic through the host path, and leaves a node that is a pg
//! client but not a host able to use [`crate::dispatch::PgBifDispatch`]
//! untouched.
//!
//! ## Async bridge
//!
//! Every host request is admitted synchronously onto [`PgHostHandle`]'s command
//! lane, then its reply is awaited through DREAM's native trap seam. The
//! scheduler parks only the calling process; unrelated reductions continue.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_host_runtime::{HostRuntimeError, PgHostHandle};
use dreamvm_term::{Pid as DreamPid, ReprView, Term, VmIdentityDomain};
use erly_symbols::Atom as ErlAtom;

use crate::error::PgBifError;
use crate::term_conv::{
    dream_to_etf_group, dream_to_etf_group_for_read, erl_ref_to_dream,
    etf_groups_to_dream_list_in_domain, etf_pids_to_dream_list_in_domain,
    etf_to_dream_group_in_domain, extract_pids, extract_ref, extract_scope_atom,
};

// ---------------------------------------------------------------------------
// PgHostBifId
// ---------------------------------------------------------------------------

/// A handle to one host-side pg BIF entry, issued by
/// [`PgHostBifDispatch::lookup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgHostBifId(u8);

impl PgHostBifId {
    const JOIN: Self = Self(0);
    const LEAVE: Self = Self(1);
    const MONITOR_SCOPE: Self = Self(2);
    const MONITOR: Self = Self(3);
    const DEMONITOR: Self = Self(4);
    const GET_MEMBERS: Self = Self(5);
    const GET_LOCAL_MEMBERS: Self = Self(6);
    const WHICH_GROUPS: Self = Self(7);
}

// ---------------------------------------------------------------------------
// PgHostBifDispatch
// ---------------------------------------------------------------------------

/// Host-side `pg:*` BIF dispatch, backed by a supervised pg host
/// ([`PgHostHandle`]) and the VM's atom table.
///
/// Construct once at VM startup after the host task is spawned and the scope
/// name is registered in the `ProcessTable` (so inbound REG_SEND reaches the
/// host). The interpreter calls [`Self::lookup`] to recognise a `pg:*` MFA and
/// [`Self::dispatch`] to run it.
///
/// ## Caller-pid sentinel (subscriber cleanup)
///
/// `pg:monitor_scope/1` and `pg:monitor/2` subscribe the *calling* process to
/// membership events. The `dispatch` method accepts the caller's pid explicitly
/// (the interpreter threads it for struct-dispatch BIFs; stateless BIFs use
/// `#[bif(wants_process = true)]` instead).
///
/// The host task owns the `Ref -> (caller_pid, scope)` mapping.
/// [`Self::cleanup_dead_subscriber`] is the process-exit integration hook; its
/// ordered fire-and-forget command removes every subscription even when the
/// process dropped the original monitor completion before observing the ref.
/// The current scheduler assembly does not yet wire that hook automatically.
pub struct PgHostBifDispatch {
    handle: PgHostHandle,
    atom_table: Arc<AtomTable>,
    /// This DREAM node's own name. `join/3` / `leave/3` validate pid locality
    /// against it in list order so a `{nolocal, Bad}` reason names the first
    /// bad element exactly as OTP's `ensure_local/1` does. Must be the same
    /// identity domain the host task captured when it was spawned, so the
    /// BIF-side and host-side locality checks cannot drift apart.
    identity_domain: VmIdentityDomain,
}

impl PgHostBifDispatch {
    /// Build a host-backed dispatch table around a spawned host handle.
    ///
    /// The VM identity authority is derived from `handle`; accepting it as a
    /// second argument would let a caller accidentally pair the host with a
    /// different VM or distribution incarnation.
    pub fn new(handle: PgHostHandle, atom_table: Arc<AtomTable>) -> Self {
        let identity_domain = handle.identity_domain().clone();
        Self {
            handle,
            atom_table,
            identity_domain,
        }
    }

    /// Look up a host-side pg BIF by MFA.
    ///
    /// Returns `Some` for the eight host-backed `pg:*` BIFs; `None` for any
    /// other MFA.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<PgHostBifId> {
        match (module, function, arity) {
            ("pg", "join", 3) => Some(PgHostBifId::JOIN),
            ("pg", "leave", 3) => Some(PgHostBifId::LEAVE),
            ("pg", "monitor_scope", 1) => Some(PgHostBifId::MONITOR_SCOPE),
            ("pg", "monitor", 2) => Some(PgHostBifId::MONITOR),
            ("pg", "demonitor", 2) => Some(PgHostBifId::DEMONITOR),
            ("pg", "get_members", 2) => Some(PgHostBifId::GET_MEMBERS),
            ("pg", "get_local_members", 2) => Some(PgHostBifId::GET_LOCAL_MEMBERS),
            ("pg", "which_groups", 1) => Some(PgHostBifId::WHICH_GROUPS),
            _ => None,
        }
    }

    /// Dispatch a host-side pg BIF call by id.
    ///
    /// `caller_pid` is the pid of the BEAM process that issued the call. It is
    /// used as the subscription owner for `monitor_scope/1` and `monitor/2`:
    /// the host delivers `{Ref, join|leave, Group, Pids}` notifications to
    /// this pid. The embedding's process-exit path must call
    /// [`Self::cleanup_dead_subscriber`] to sweep its subscriptions.
    ///
    /// Pass the interpreter's provenance-preserving process pid here. For the remaining
    /// BIFs (`join`, `leave`, `demonitor`, the read BIFs) the `caller_pid` is
    /// ignored; pass any valid pid.
    ///
    /// # Errors
    ///
    /// Returns `Err(Exception)` for argument-validation failures (a non-atom
    /// `Scope`, a non-local pid, an unsupported group shape) and for host-side
    /// faults, each mapped by [`PgBifError::into_exception`].
    pub fn dispatch(
        &self,
        id: PgHostBifId,
        args: &[Term],
        caller_pid: &DreamPid,
    ) -> Result<NativeOutcome, Exception> {
        match id {
            PgHostBifId::JOIN => self.bif_join(args),
            PgHostBifId::LEAVE => self.bif_leave(args),
            PgHostBifId::MONITOR_SCOPE => self.bif_monitor_scope(args, caller_pid),
            PgHostBifId::MONITOR => self.bif_monitor(args, caller_pid),
            PgHostBifId::DEMONITOR => self.bif_demonitor(args),
            PgHostBifId::GET_MEMBERS => self.bif_get_members(args),
            PgHostBifId::GET_LOCAL_MEMBERS => self.bif_get_local_members(args),
            PgHostBifId::WHICH_GROUPS => self.bif_which_groups(args),
            // `PgHostBifId` is opaque and only `lookup` mints one, so this arm
            // is unreachable through the public API. If it is ever reached the
            // honest report is "no such BIF", which is what `error:undef` says;
            // the sibling `PgBifDispatch::dispatch` answers the same way.
            _ => Err(Exception::error(atom("undef"))),
        }
    }

    /// Sweep all subscriptions owned by `pid` and cancel them.
    ///
    /// Process-exit integration hook for a process that called
    /// `pg:monitor_scope/1` or `pg:monitor/2`. Calling it ensures the pg scope
    /// server does not continue delivering notifications to a dead mailbox.
    ///
    /// The current scheduler assembly does not yet invoke this hook
    /// automatically. An assembly that exposes this low-level host dispatch
    /// must call it from its process-exit path.
    ///
    /// Mirrors the OTP `data_publisher` `{'DOWN', subscribe}` handler, which
    /// calls `remove_subscribe(Ref, State)` when the subscriber process exits.
    /// The cancellation is best-effort: a scope server that is already gone or
    /// a ref it no longer holds is silently ignored.
    pub fn cleanup_dead_subscriber(&self, pid: &DreamPid) {
        if pid.local_parts(&self.identity_domain).is_none() {
            return;
        }
        // Best-effort: the host may already be gone. The host task owns the
        // references and their scopes, so cleanup remains correct when a
        // monitor completion was dropped before its ref reached the caller.
        let _ = self.handle.subscriber_down(pid.clone());
    }

    /// Map a `HostRuntimeError` to a [`PgBifError`] (then a BEAM exception).
    ///
    /// The host's typed [`HostRuntimeError::PidNotLocal`] carries the offending
    /// pid, so it maps to OTP's `error:{nolocal, Pid}` without string-matching
    /// on a flattened message. Every other host failure (host gone, etc.) is a
    /// DREAM-extension infra fault.
    fn host_err(e: HostRuntimeError) -> PgBifError {
        match e {
            HostRuntimeError::PidNotLocal { pid } => {
                PgBifError::NotLocal(Term::pid(DreamPid::external(pid)))
            }
            other => PgBifError::Host(other.to_string()),
        }
    }

    // -----------------------------------------------------------------------
    // pg:join/3 -- join one or more local pids to a group
    // -----------------------------------------------------------------------

    /// `pg:join(Scope, Group, PidOrPids) -> ok`
    ///
    /// Adds the given local pid(s) to `Group` in the host scope via a single
    /// atomic `PgHost::join_many` (OTP issues one `data_publisher:update` over
    /// the whole add set). OTP argument-validation error classes:
    /// - a non-pid, non-list `PidOrPids` misses the head guard
    ///   (`when is_pid; is_list`) -> `error:function_clause`;
    /// - a non-pid list element or a non-local pid -> `error:{nolocal, Bad}`
    ///   (`ensure_local/1`).
    fn bif_join(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 3, "pg:join/3 needs exactly 3 args");
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        let pids =
            extract_pids(&args[2], &self.identity_domain).map_err(PgBifError::into_exception)?;
        dreamvm_resources::native_trap::trap_future_with(
            self.handle.join_in(scope, group, pids),
            |result| {
                result
                    .map(|()| ok_atom())
                    .map_err(|error| Self::host_err(error).into_exception())
            },
            pg_host_dead,
        )
    }

    // -----------------------------------------------------------------------
    // pg:leave/3 -- remove one or more local pids from a group
    // -----------------------------------------------------------------------

    /// `pg:leave(Scope, Group, PidOrPids) -> ok | not_joined`
    ///
    /// Removes one occurrence of each given pid from `Group` via a single
    /// atomic `PgHost::leave_many`. OTP returns `not_joined` only when none of
    /// the pids were members (the list-path semantics); the host reports that
    /// as `Ok(false)`, which maps to the `not_joined` atom. Argument-validation
    /// error classes match `join/3` (function_clause / {nolocal, Bad}).
    fn bif_leave(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 3, "pg:leave/3 needs exactly 3 args");
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        let pids =
            extract_pids(&args[2], &self.identity_domain).map_err(PgBifError::into_exception)?;

        dreamvm_resources::native_trap::trap_future_with(
            self.handle.leave_in(scope, group, pids),
            |result| {
                result
                    .map(|removed_any| {
                        if removed_any {
                            ok_atom()
                        } else {
                            atom("not_joined")
                        }
                    })
                    .map_err(|error| Self::host_err(error).into_exception())
            },
            pg_host_dead,
        )
    }

    // -----------------------------------------------------------------------
    // pg:monitor_scope/1 -- subscribe the caller to every group
    // -----------------------------------------------------------------------

    /// `pg:monitor_scope(Scope) -> {Ref, #{Group => [Pid]}}`
    ///
    /// Subscribes `caller_pid` to membership changes across the whole scope and
    /// returns the subscription `Ref` plus the current snapshot as a map of
    /// `Group => [Pid]`. Subsequent changes arrive as `{Ref, join|leave, Group,
    /// Pids}` messages delivered to `caller_pid`.
    ///
    /// The host task records `caller_pid` with the new reference so the
    /// process-exit integration can call [`Self::cleanup_dead_subscriber`] and
    /// sweep the subscription, mirroring the OTP `data_publisher` monitor
    /// placed with `[{tag, {'DOWN', subscribe}}]`.
    fn bif_monitor_scope(
        &self,
        args: &[Term],
        caller_pid: &DreamPid,
    ) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 1, "pg:monitor_scope/1 needs exactly 1 arg");
        if caller_pid.local_parts(&self.identity_domain).is_none() {
            return Err(PgBifError::NotLocal(Term::pid(caller_pid.clone())).into_exception());
        }
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let request = self.handle.monitor_scope_in(scope, caller_pid.to_erly());
        let atom_table = Arc::clone(&self.atom_table);
        let identity_domain = self.identity_domain.clone();
        dreamvm_resources::native_trap::trap_future_with(
            request,
            move |result| {
                let (ref_, snapshot) =
                    result.map_err(|error| Self::host_err(error).into_exception())?;
                let dream_ref = erl_ref_to_dream(&ref_, &identity_domain)
                    .map_err(PgBifError::into_exception)?;
                let mut pairs = Vec::with_capacity(snapshot.len());
                for (group_etf, pids) in snapshot {
                    let group =
                        etf_to_dream_group_in_domain(&group_etf, &atom_table, &identity_domain)
                            .map_err(PgBifError::into_exception)?;
                    pairs.push((
                        group,
                        etf_pids_to_dream_list_in_domain(pids, &identity_domain)
                            .map_err(PgBifError::into_exception)?,
                    ));
                }
                Ok(Term::tuple(vec![
                    Term::reference(dream_ref),
                    Term::map_from_pairs(pairs),
                ]))
            },
            pg_host_dead,
        )
    }

    // -----------------------------------------------------------------------
    // pg:monitor/2 -- subscribe the caller to one group
    // -----------------------------------------------------------------------

    /// `pg:monitor(Scope, Group) -> {Ref, [Pid]}`
    ///
    /// Subscribes `caller_pid` to one group and returns the subscription `Ref`
    /// plus that group's current members.
    ///
    /// The host task records `caller_pid` with the new reference so the
    /// process-exit integration can call [`Self::cleanup_dead_subscriber`] and
    /// sweep the subscription.
    fn bif_monitor(
        &self,
        args: &[Term],
        caller_pid: &DreamPid,
    ) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:monitor/2 needs exactly 2 args");
        if caller_pid.local_parts(&self.identity_domain).is_none() {
            return Err(PgBifError::NotLocal(Term::pid(caller_pid.clone())).into_exception());
        }
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        let request = self.handle.monitor_in(scope, group, caller_pid.to_erly());
        let identity_domain = self.identity_domain.clone();
        dreamvm_resources::native_trap::trap_future_with(
            request,
            move |result| {
                let (ref_, members) =
                    result.map_err(|error| Self::host_err(error).into_exception())?;
                let dream_ref = erl_ref_to_dream(&ref_, &identity_domain)
                    .map_err(PgBifError::into_exception)?;
                Ok(Term::tuple(vec![
                    Term::reference(dream_ref),
                    etf_pids_to_dream_list_in_domain(members, &identity_domain)
                        .map_err(PgBifError::into_exception)?,
                ]))
            },
            pg_host_dead,
        )
    }

    // -----------------------------------------------------------------------
    // pg:demonitor/2 -- cancel a subscription
    // -----------------------------------------------------------------------

    /// `pg:demonitor(Scope, Ref) -> ok`
    ///
    /// Cancels the subscription identified by `Ref`. Always returns `ok`
    /// (idempotent, matching OTP 29+).
    ///
    /// OTP 28 returned `false` for an unknown/already-cancelled ref; OTP 29
    /// delegates to `data_publisher:unsubscribe/2` (idempotent) then
    /// `flush/1` which always returns `ok`. DREAM follows the OTP 29 shape.
    ///
    /// The host task removes the ref from its owner map together with the
    /// subscription.
    fn bif_demonitor(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:demonitor/2 needs exactly 2 args");
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let dream_ref =
            extract_ref(&args[1], &self.identity_domain).map_err(PgBifError::into_exception)?;
        dreamvm_resources::native_trap::trap_future_with(
            self.handle.demonitor_in(scope, dream_ref),
            |result| {
                result
                    .map(|_removed| ok_atom())
                    .map_err(|error| Self::host_err(error).into_exception())
            },
            pg_host_dead,
        )
    }

    // -----------------------------------------------------------------------
    // pg:get_members/2 -- merged overlay (local + remote)
    // -----------------------------------------------------------------------

    /// `pg:get_members(Scope, Group) -> [pid()]`
    ///
    /// Returns the merged overlay: local members plus every connected peer's
    /// contribution. A non-atom Scope yields `[]` (OTP's guard-free
    /// `try`/`catch` shape).
    fn bif_get_members(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_members/2 needs exactly 2 args");
        let Some((scope, group)) = self.optional_scope_group(args) else {
            return Ok(NativeOutcome::Return(Term::nil()));
        };
        let identity_domain = self.identity_domain.clone();
        dreamvm_resources::native_trap::trap_future_with(
            self.handle.get_members_in(scope, group),
            move |result| {
                let pids = result.map_err(|error| Self::host_err(error).into_exception())?;
                etf_pids_to_dream_list_in_domain(pids, &identity_domain)
                    .map_err(PgBifError::into_exception)
            },
            pg_host_dead,
        )
    }

    /// `pg:get_local_members(Scope, Group) -> [pid()]`: members on this node
    /// only, from the merged overlay. A non-atom Scope yields `[]`.
    fn bif_get_local_members(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_local_members/2 needs exactly 2 args");
        let Some((scope, group)) = self.optional_scope_group(args) else {
            return Ok(NativeOutcome::Return(Term::nil()));
        };
        let identity_domain = self.identity_domain.clone();
        dreamvm_resources::native_trap::trap_future_with(
            self.handle.get_local_members_in(scope, group),
            move |result| {
                let pids = result.map_err(|error| Self::host_err(error).into_exception())?;
                etf_pids_to_dream_list_in_domain(pids, &identity_domain)
                    .map_err(PgBifError::into_exception)
            },
            pg_host_dead,
        )
    }

    /// `pg:which_groups(Scope) -> [group()]`: groups in the merged overlay.
    ///
    /// A non-atom Scope fails the `is_atom` clause guard and raises
    /// `function_clause`, matching `pg:which_groups/1`.
    fn bif_which_groups(&self, args: &[Term]) -> Result<NativeOutcome, Exception> {
        debug_assert_eq!(args.len(), 1, "pg:which_groups/1 needs exactly 1 arg");
        let scope = extract_scope_atom(&args[0]).map_err(|e| match e {
            PgBifError::ScopeNotAtom => PgBifError::ScopeNotAtomFunctionClause.into_exception(),
            other => other.into_exception(),
        })?;
        let atom_table = Arc::clone(&self.atom_table);
        let identity_domain = self.identity_domain.clone();
        dreamvm_resources::native_trap::trap_future_with(
            self.handle.which_groups_in(scope),
            move |result| {
                let groups = result.map_err(|error| Self::host_err(error).into_exception())?;
                etf_groups_to_dream_list_in_domain(groups, &atom_table, &identity_domain)
                    .map_err(PgBifError::into_exception)
            },
            pg_host_dead,
        )
    }

    // -----------------------------------------------------------------------
    // helpers
    // -----------------------------------------------------------------------

    /// Shared `get_members` / `get_local_members` argument handling: `None`
    /// means the caller returns `[]`, an atom Scope plus an encodable group is
    /// returned so the read routes to the named scope's overlay.
    ///
    /// Mirrors OTP's guard-free `try`/`catch`: neither a non-atom Scope nor an
    /// unencodable Group can raise out of these two BIFs
    /// (`lib/kernel/src/pg.erl` `get_members/2`, `get_local_members/2`).
    fn optional_scope_group(&self, args: &[Term]) -> Option<(ErlAtom, erly_etf::Term)> {
        let ReprView::Atom(idx) = args[0].view() else {
            return None;
        };
        let scope = idx.atom().clone();
        let group = dream_to_etf_group_for_read(&args[1])?;
        Some((scope, group))
    }
}

/// The `ok` result atom.
fn ok_atom() -> Term {
    atom("ok")
}

/// A host trap producer that ends without publishing a reply is equivalent to
/// the supervised host disappearing.
fn pg_host_dead() -> Result<Term, Exception> {
    Err(PgHostBifDispatch::host_err(HostRuntimeError::HostGone).into_exception())
}

/// Build an interner-free atom result term (`ok`, `false`, `not_joined`).
fn atom(name: &str) -> Term {
    Term::atom_indexed(dreamvm_term::AtomIndex::pack(
        erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static result atom"),
        0,
        0,
    ))
}
