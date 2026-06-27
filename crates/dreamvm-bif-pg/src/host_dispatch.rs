//! `PgHostBifDispatch` -- the host-side `pg:*` BIFs (v0.5 C7).
//!
//! Where [`crate::dispatch::PgBifDispatch`] is the v0.4 *client* surface
//! (read-only RPC to a remote C BEAM pg host), this is the v0.5 *host* surface:
//! DREAM hosts a local pg scope server (the supervised `erly-pg-host-tokio`
//! task behind a [`PgHostHandle`]), so the mutating BIFs OTP keeps local --
//! `join/3`, `leave/3`, `monitor_scope/1`, `monitor/2`, `demonitor/2` -- become
//! implementable. The read BIFs (`get_members/2`, `get_local_members/2`,
//! `which_groups/1`) route to the host's *merged overlay* (local + every
//! connected peer's contribution), which is what OTP's `get_members` returns.
//!
//! These were deferred at v0.4 with a principled engineering reason: they need
//! a local `data_publisher` scope process, which is exactly what C6's
//! `dreamvm-host-runtime` now provides. OTP's `pg:join/3` calls
//! `ensure_local(PidOrPids)` (local pids only) then dispatches to the local
//! scope server (`pg.erl` lines 235-241); the host enforces the same locality
//! check (`PgHost::ensure_local`).
//!
//! ## Why a separate dispatch from `PgBifDispatch`
//!
//! `PgBifDispatch<A>` is generic over an `AsyncAdapter` (the client connection)
//! and stateless beyond that connection. The host BIFs are backed by the
//! `PgHostHandle` command channel, a different backend with no adapter generic.
//! Keeping them in their own struct avoids threading an unrelated generic
//! through the host path and keeps the v0.4 client surface untouched (a node
//! that is a pg *client* but not a *host* still uses `PgBifDispatch`).
//!
//! ## Sync bridge
//!
//! BIF dispatch is synchronous; `PgHostHandle`'s query methods already block on
//! the host task via the runtime handle they were built with. So these arms are
//! plain synchronous calls -- the async bridge lives inside the handle.
//!
//! OTP references:
//! - `pg:join/3` / `leave/3`: `lib/kernel/src/pg.erl` lines 235-268,
//!   `ensure_local/1` lines 660-672.
//! - `pg:monitor_scope/1`: `lib/kernel/src/pg.erl` (returns `{Ref, #{Group =>
//!   [Pid]}}`).
//! - `pg:monitor/2`: `lib/kernel/src/pg.erl` (returns `{Ref, [Pid]}`).
//! - `pg:demonitor/2`: `lib/kernel/src/pg.erl` lines 350-352 (returns `ok`;
//!   `unsubscribe/2` + `flush/1`, OTP 29 idempotent shape).
//! - `pg:get_members/2`: `lib/kernel/src/pg.erl` lines 357-375.

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_error::Exception;
use dreamvm_host_runtime::{HostRuntimeError, PgHostHandle};
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid, Ref as ErlRef};

use crate::error::PgBifError;
use crate::term_conv::{
    dream_to_etf_group, erl_ref_to_dream, etf_groups_to_dream_list, etf_pids_to_dream_list,
    extract_pids, extract_ref, extract_scope_atom,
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
/// Construct once at VM startup after the host task is spawned (C6) and the
/// scope name is registered in the `ProcessTable` (so inbound REG_SEND reaches
/// the host). The interpreter calls [`Self::lookup`] to recognise a `pg:*` MFA
/// and [`Self::dispatch`] to run it.
///
/// ## Caller-pid sentinel (subscriber cleanup)
///
/// `pg:monitor_scope/1` and `pg:monitor/2` subscribe the *calling* process to
/// membership events. The `dispatch` method accepts the caller's pid explicitly
/// (the interpreter threads it for struct-dispatch BIFs; stateless BIFs use
/// `#[bif(wants_process = true)]` instead).
///
/// `PgHostBifDispatch` tracks the `Ref -> caller_pid` mapping in
/// `subscriber_map`. When the calling process exits, the interpreter (or
/// scheduler) calls [`Self::cleanup_dead_subscriber`] with the dead pid; this
/// sweeps all subscriptions that pid owns by calling through to the host's
/// `demonitor`. This mirrors OTP's `data_publisher:remove_subscribe/2` path
/// triggered by `{{'DOWN', subscribe}, Ref, process, Pid, ...}`
/// (`data_publisher.erl` line 261).
///
/// The interpreter wiring (Signal::Down -> cleanup_dead_subscriber) is a
/// follow-up once the `PgHostBifDispatch` context slot lands in the scheduler.
/// The mechanism itself is complete and tested here.
pub struct PgHostBifDispatch {
    handle: PgHostHandle,
    atom_table: Arc<AtomTable>,
    /// This DREAM node's own name. `join/3` / `leave/3` validate pid locality
    /// against it in list order so a `{nolocal, Bad}` reason names the FIRST
    /// bad element exactly as OTP's `ensure_local/1` does. Must be the same
    /// name the host task's erly node carries (the name passed to
    /// `PgHostHandle::spawn`), so the BIF-side and host-side locality checks
    /// agree.
    self_node: ErlAtom,
    /// Maps subscription `Ref` -> the caller pid that owns the subscription and
    /// the scope it was made in.
    ///
    /// Populated in `bif_monitor_scope` / `bif_monitor`; swept in
    /// `cleanup_dead_subscriber` and `bif_demonitor`. The scope is recorded so a
    /// sweep on subscriber exit demonitors in the *same* named scope the
    /// subscription lives in (each scope is an independent registry). Mirrors OTP
    /// `data_publisher`'s `subscribe_refs` map (`data_publisher.erl` line 80,
    /// `#{reference() => subscription()}`).
    subscriber_map: HashMap<ErlRef, (ErlPid, ErlAtom)>,
}

impl PgHostBifDispatch {
    /// Build a host-backed dispatch table around a spawned host handle.
    ///
    /// `self_node` is the DREAM node's own name (the same name passed to
    /// [`PgHostHandle::spawn`]); it is the locality reference for `join/3` /
    /// `leave/3` argument validation.
    pub fn new(handle: PgHostHandle, atom_table: Arc<AtomTable>, self_node: ErlAtom) -> Self {
        Self {
            handle,
            atom_table,
            self_node,
            subscriber_map: HashMap::new(),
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
    /// this pid, and `cleanup_dead_subscriber` sweeps all subscriptions owned
    /// by it when the process exits.
    ///
    /// Pass the interpreter's `process.pid.inner()` here. For the remaining
    /// BIFs (`join`, `leave`, `demonitor`, the read BIFs) the `caller_pid` is
    /// ignored; pass any valid pid.
    ///
    /// OTP reference: `data_publisher:subscribe/2` (`data_publisher.erl` line
    /// 153) implicitly uses `From = {Pid, _Tag}` from `gen_server:call` to
    /// capture the subscriber pid; `handle_call({subscribe, ...}, {Pid, ...})`
    /// line 182 makes it explicit.
    pub fn dispatch(
        &mut self,
        id: PgHostBifId,
        args: &[Term],
        caller_pid: &ErlPid,
    ) -> Result<Term, Exception> {
        match id {
            PgHostBifId::JOIN => self.bif_join(args),
            PgHostBifId::LEAVE => self.bif_leave(args),
            PgHostBifId::MONITOR_SCOPE => self.bif_monitor_scope(args, caller_pid),
            PgHostBifId::MONITOR => self.bif_monitor(args, caller_pid),
            PgHostBifId::DEMONITOR => self.bif_demonitor(args),
            PgHostBifId::GET_MEMBERS => self.bif_get_members(args),
            PgHostBifId::GET_LOCAL_MEMBERS => self.bif_get_local_members(args),
            PgHostBifId::WHICH_GROUPS => self.bif_which_groups(args),
            _ => Err(PgBifError::NotAPid.into_exception()),
        }
    }

    /// Sweep all subscriptions owned by `pid` and cancel them.
    ///
    /// Called by the scheduler when a process that called `pg:monitor_scope/1`
    /// or `pg:monitor/2` exits, ensuring the pg scope server does not continue
    /// delivering notifications to a dead mailbox.
    ///
    /// Mirrors OTP `data_publisher`'s `{'DOWN', subscribe}` handler
    /// (`data_publisher.erl` line 261), which calls `remove_subscribe(Ref,
    /// State)` when the subscriber process exits.
    ///
    /// The Signal::Down -> cleanup wiring is a follow-up once the
    /// `PgHostBifDispatch` context slot lands in the scheduler (the mechanism
    /// is complete and tested here; the interpreter integration is deferred
    /// pending the context slot).
    pub fn cleanup_dead_subscriber(&mut self, pid: &ErlPid) {
        let owned: Vec<(ErlRef, ErlAtom)> = self
            .subscriber_map
            .iter()
            .filter_map(|(ref_, (owner, scope))| {
                if owner == pid {
                    Some((ref_.clone(), scope.clone()))
                } else {
                    None
                }
            })
            .collect();

        for (ref_, scope) in owned {
            self.subscriber_map.remove(&ref_);
            // Best-effort: the host may already be gone or the ref unknown.
            // Demonitor in the scope the subscription was made in.
            let _ = self.handle.demonitor_in(scope, ref_);
        }
    }

    /// Map a `HostRuntimeError` to a `PgBifError` (then a BEAM exception).
    ///
    /// The host's typed [`HostRuntimeError::PidNotLocal`] carries the offending
    /// pid, so it maps to OTP's `error:{nolocal, Pid}` -- no string-matching on
    /// a flattened message (the smell the Z3 review flagged). Every other host
    /// failure (host gone, etc.) is a DREAM-extension infra fault.
    fn host_err(e: HostRuntimeError) -> PgBifError {
        match e {
            HostRuntimeError::PidNotLocal { pid } => {
                PgBifError::NotLocal(Term::pid(dreamvm_term::Pid::new(pid)))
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
    ///
    /// OTP reference: `pg.erl::join/3` lines 235-241, `ensure_local/1` lines
    /// 657-668.
    fn bif_join(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 3, "pg:join/3 needs exactly 3 args");
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        let pids = extract_pids(&args[2], &self.self_node).map_err(PgBifError::into_exception)?;
        self.handle
            .join_in(scope, group, pids)
            .map_err(|e| Self::host_err(e).into_exception())?;
        Ok(ok_atom())
    }

    // -----------------------------------------------------------------------
    // pg:leave/3 -- remove one or more local pids from a group
    // -----------------------------------------------------------------------

    /// `pg:leave(Scope, Group, PidOrPids) -> ok | not_joined`
    ///
    /// Removes one occurrence of each given pid from `Group` via a single
    /// atomic `PgHost::leave_many`. OTP returns `not_joined` only when NONE of
    /// the pids were members (the list-path semantics); the host reports that
    /// as `Ok(false)`, which maps to the `not_joined` atom. Argument-validation
    /// error classes match `join/3` (function_clause / {nolocal, Bad}).
    ///
    /// OTP reference: `pg.erl::leave/3` lines 259-268, `ensure_local/1` lines
    /// 657-668.
    fn bif_leave(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 3, "pg:leave/3 needs exactly 3 args");
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        let pids = extract_pids(&args[2], &self.self_node).map_err(PgBifError::into_exception)?;

        let removed_any = self
            .handle
            .leave_in(scope, group, pids)
            .map_err(|e| Self::host_err(e).into_exception())?;
        if removed_any {
            Ok(ok_atom())
        } else {
            Ok(atom("not_joined"))
        }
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
    /// The `caller_pid` is recorded in `subscriber_map` so that
    /// `cleanup_dead_subscriber` can sweep the subscription when the process
    /// exits, mirroring OTP `data_publisher`'s `erlang:monitor(process, Pid,
    /// [{tag, {'DOWN', subscribe}}])` (`data_publisher.erl` line 183).
    ///
    /// OTP reference: `pg.erl::monitor_scope/1` -> `data_publisher:subscribe/2`.
    fn bif_monitor_scope(&mut self, args: &[Term], caller_pid: &ErlPid) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 1, "pg:monitor_scope/1 needs exactly 1 arg");
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let (ref_, snapshot) = self
            .handle
            .monitor_scope_in(scope.clone(), caller_pid.clone())
            .map_err(|e| Self::host_err(e).into_exception())?;

        self.subscriber_map
            .insert(ref_.clone(), (caller_pid.clone(), scope));

        let mut pairs = Vec::with_capacity(snapshot.len());
        for (group_etf, pids) in snapshot {
            let group = single_etf_to_dream(&group_etf, &self.atom_table)?;
            pairs.push((group, etf_pids_to_dream_list(pids)));
        }
        let snapshot_map = Term::map_from_pairs(pairs);
        Ok(Term::tuple(vec![erl_ref_to_dream(ref_), snapshot_map]))
    }

    // -----------------------------------------------------------------------
    // pg:monitor/2 -- subscribe the caller to one group
    // -----------------------------------------------------------------------

    /// `pg:monitor(Scope, Group) -> {Ref, [Pid]}`
    ///
    /// Subscribes `caller_pid` to one group and returns the subscription `Ref`
    /// plus that group's current members.
    ///
    /// The `caller_pid` is recorded in `subscriber_map` so that
    /// `cleanup_dead_subscriber` can sweep the subscription when the process
    /// exits. OTP reference: `pg.erl::monitor/2` ->
    /// `data_publisher:subscribe/2` (`data_publisher.erl` line 153).
    fn bif_monitor(&mut self, args: &[Term], caller_pid: &ErlPid) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:monitor/2 needs exactly 2 args");
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        let (ref_, members) = self
            .handle
            .monitor_in(scope.clone(), group, caller_pid.clone())
            .map_err(|e| Self::host_err(e).into_exception())?;

        self.subscriber_map
            .insert(ref_.clone(), (caller_pid.clone(), scope));

        Ok(Term::tuple(vec![
            erl_ref_to_dream(ref_),
            etf_pids_to_dream_list(members),
        ]))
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
    /// Also removes the ref from `subscriber_map` so `cleanup_dead_subscriber`
    /// does not attempt to demonitor an already-cancelled ref.
    ///
    /// OTP reference: `pg.erl::demonitor/2` (kernel-11.0.1, OTP 29.0.1).
    fn bif_demonitor(&mut self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:demonitor/2 needs exactly 2 args");
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let ref_ = extract_ref(&args[1]).map_err(PgBifError::into_exception)?;
        self.subscriber_map.remove(&ref_);
        let _removed = self
            .handle
            .demonitor_in(scope, ref_)
            .map_err(|e| Self::host_err(e).into_exception())?;
        Ok(ok_atom())
    }

    // -----------------------------------------------------------------------
    // pg:get_members/2 -- merged overlay (local + remote)
    // -----------------------------------------------------------------------

    /// `pg:get_members(Scope, Group) -> [pid()]`
    ///
    /// Returns the merged overlay: local members plus every connected peer's
    /// contribution. A non-atom Scope yields `[]` (OTP's guard-free
    /// `try`/`catch` shape, `pg.erl` lines 369-375).
    ///
    /// OTP reference: `pg.erl::get_members/2` lines 357-375.
    fn bif_get_members(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_members/2 needs exactly 2 args");
        let Some((scope, group)) = self.optional_scope_group(args)? else {
            return Ok(Term::nil());
        };
        let pids = self
            .handle
            .get_members_in(scope, group)
            .map_err(|e| Self::host_err(e).into_exception())?;
        Ok(etf_pids_to_dream_list(pids))
    }

    /// `pg:get_local_members(Scope, Group) -> [pid()]` -- members on this node.
    ///
    /// OTP reference: `pg.erl::get_local_members/2` lines 380-398.
    fn bif_get_local_members(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_local_members/2 needs exactly 2 args");
        let Some((scope, group)) = self.optional_scope_group(args)? else {
            return Ok(Term::nil());
        };
        let pids = self
            .handle
            .get_local_members_in(scope, group)
            .map_err(|e| Self::host_err(e).into_exception())?;
        Ok(etf_pids_to_dream_list(pids))
    }

    /// `pg:which_groups(Scope) -> [group()]` -- groups in the merged overlay.
    ///
    /// A non-atom Scope fails the `is_atom` clause guard and raises
    /// `function_clause` (`pg.erl::which_groups/1` line 412).
    ///
    /// OTP reference: `pg.erl::which_groups/1` lines 406-413.
    fn bif_which_groups(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 1, "pg:which_groups/1 needs exactly 1 arg");
        let scope = extract_scope_atom(&args[0]).map_err(|e| match e {
            PgBifError::ScopeNotAtom => PgBifError::ScopeNotAtomFunctionClause.into_exception(),
            other => other.into_exception(),
        })?;
        let groups = self
            .handle
            .which_groups_in(scope)
            .map_err(|e| Self::host_err(e).into_exception())?;
        etf_groups_to_dream_list(groups, &self.atom_table).map_err(PgBifError::into_exception)
    }

    // -----------------------------------------------------------------------
    // helpers
    // -----------------------------------------------------------------------

    /// Shared `get_members` / `get_local_members` argument handling: a non-atom
    /// Scope yields `Ok(None)` (the caller returns `[]`), an atom Scope decodes
    /// the group into ETF and is returned alongside it so the read routes to the
    /// named scope's overlay. Mirrors OTP's guard-free `try`/`catch` behaviour.
    fn optional_scope_group(
        &self,
        args: &[Term],
    ) -> Result<Option<(ErlAtom, erly_etf::Term)>, Exception> {
        let ReprView::Atom(idx) = args[0].view() else {
            return Ok(None);
        };
        let scope = idx.atom().clone();
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        Ok(Some((scope, group)))
    }
}

/// The `ok` result atom.
fn ok_atom() -> Term {
    atom("ok")
}

/// Build an interner-free atom result term (`ok`, `false`, `not_joined`).
fn atom(name: &str) -> Term {
    Term::atom_indexed(dreamvm_term::AtomIndex::pack(
        erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static result atom"),
        0,
        0,
    ))
}

/// Convert a single `erly_etf::Term` group key to a DREAM `Term`, interning
/// atoms into `atom_table`. Reuses `etf_groups_to_dream_list`'s element
/// converter by wrapping the single group in a one-element list and unwrapping.
fn single_etf_to_dream(etf: &erly_etf::Term, atom_table: &AtomTable) -> Result<Term, Exception> {
    let list = etf_groups_to_dream_list(vec![etf.clone()], atom_table)
        .map_err(PgBifError::into_exception)?;
    match list.into_repr_owned() {
        ReprOwned::Cons(cell_h, _cell_t) => Ok(cell_h),
        _ => Ok(Term::nil()),
    }
}
