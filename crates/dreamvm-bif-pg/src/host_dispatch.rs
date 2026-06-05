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
//! - `pg:demonitor/2`: `lib/kernel/src/pg.erl` (returns `ok | false`).
//! - `pg:get_members/2`: `lib/kernel/src/pg.erl` lines 357-375.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_error::Exception;
use dreamvm_host_runtime::{HostRuntimeError, PgHostHandle};
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom as ErlAtom;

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
    pub fn dispatch(&self, id: PgHostBifId, args: &[Term]) -> Result<Term, Exception> {
        match id {
            PgHostBifId::JOIN => self.bif_join(args),
            PgHostBifId::LEAVE => self.bif_leave(args),
            PgHostBifId::MONITOR_SCOPE => self.bif_monitor_scope(args),
            PgHostBifId::MONITOR => self.bif_monitor(args),
            PgHostBifId::DEMONITOR => self.bif_demonitor(args),
            PgHostBifId::GET_MEMBERS => self.bif_get_members(args),
            PgHostBifId::GET_LOCAL_MEMBERS => self.bif_get_local_members(args),
            PgHostBifId::WHICH_GROUPS => self.bif_which_groups(args),
            _ => Err(PgBifError::NotAPid.into_exception()),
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
                PgBifError::NotLocal(Term(Repr::Pid(dreamvm_term::Pid::new(pid))))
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
        // Scope must be an atom; the host owns exactly one scope, so we accept
        // any atom (the host is the scope) -- but extract it to honour the
        // `is_atom` shape OTP requires (a non-atom Scope is badarg).
        extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        // PidOrPids shape + non-pid-element validation (function_clause /
        // {nolocal, Bad}) happens here, before any state mutation -- matching
        // OTP's `ok = ensure_local(PidOrPids)` running ahead of the update.
        let pids = extract_pids(&args[2], &self.self_node).map_err(PgBifError::into_exception)?;

        // A single atomic join_many: a non-LOCAL pid is rejected for the whole
        // batch before mutation, surfaced as {nolocal, Pid} by host_err.
        self.handle
            .join(group, pids)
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
        extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        let pids = extract_pids(&args[2], &self.self_node).map_err(PgBifError::into_exception)?;

        let removed_any = self
            .handle
            .leave(group, pids)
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
    /// Subscribes the caller to membership changes across the whole scope and
    /// returns the subscription `Ref` plus the current snapshot as a map of
    /// `Group => [Pid]`. Subsequent changes arrive as `{Ref, join|leave, Group,
    /// Pids}` messages (delivered by the scheduler draining `PgHostEvents`).
    ///
    /// NB the subscriber pid is the host's bookkeeping pid; C7's notification
    /// drain routes the harvested events to the DREAM subscriber that holds the
    /// `Ref`. The caller (the BIF's process) is recorded via the
    /// `monitor_scope` command's `subscriber` argument.
    ///
    /// OTP reference: `pg.erl::monitor_scope/1`.
    fn bif_monitor_scope(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 1, "pg:monitor_scope/1 needs exactly 1 arg");
        // monitor_scope/1's subscriber is `self()`; the interpreter supplies the
        // calling pid. v0.4-style dispatch has no implicit caller in the arg
        // list, so the Scope-as-atom guard is all we can check here, and the
        // subscriber is the host's own pid until the full scheduler wiring (G1)
        // threads the caller pid. We extract Scope to honour the `is_atom`
        // shape and record the subscription under a self-pid sentinel: the
        // notification routing keys on the returned Ref, not the subscriber.
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let subscriber = erly_symbols::Pid::new(scope, 0, 0, 1);
        let (ref_, snapshot) = self
            .handle
            .monitor_scope(subscriber)
            .map_err(|e| Self::host_err(e).into_exception())?;

        // Build `{Ref, #{Group => [Pid]}}`.
        let mut pairs = Vec::with_capacity(snapshot.len());
        for (group_etf, pids) in snapshot {
            let group = single_etf_to_dream(&group_etf, &self.atom_table)?;
            pairs.push((group, etf_pids_to_dream_list(pids)));
        }
        // pg's monitor_scope snapshot is an arbitrarily-ordered iteration over
        // the host's group ETS; `map_from_pairs` sorts + dedups so the
        // resulting `#{Group => [Pid]}` map satisfies the Repr::Map sort-key
        // invariant required for is_map_key / maps:get downstream.
        let snapshot_map = Term::map_from_pairs(pairs);
        Ok(Term(Repr::Tuple(vec![
            erl_ref_to_dream(ref_),
            snapshot_map,
        ])))
    }

    // -----------------------------------------------------------------------
    // pg:monitor/2 -- subscribe the caller to one group
    // -----------------------------------------------------------------------

    /// `pg:monitor(Scope, Group) -> {Ref, [Pid]}`
    ///
    /// Subscribes the caller to one group and returns the subscription `Ref`
    /// plus that group's current members.
    ///
    /// OTP reference: `pg.erl::monitor/2`.
    fn bif_monitor(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:monitor/2 needs exactly 2 args");
        let scope = extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        let subscriber = erly_symbols::Pid::new(scope, 0, 0, 1);
        let (ref_, members) = self
            .handle
            .monitor(group, subscriber)
            .map_err(|e| Self::host_err(e).into_exception())?;
        Ok(Term(Repr::Tuple(vec![
            erl_ref_to_dream(ref_),
            etf_pids_to_dream_list(members),
        ])))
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
    /// OTP reference: `pg.erl::demonitor/2` (kernel-11.0.1, OTP 29.0.1).
    fn bif_demonitor(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:demonitor/2 needs exactly 2 args");
        extract_scope_atom(&args[0]).map_err(PgBifError::into_exception)?;
        let ref_ = extract_ref(&args[1]).map_err(PgBifError::into_exception)?;
        // Idempotent unsubscribe; result is discarded (OTP 29 always returns ok).
        let _removed = self
            .handle
            .demonitor(ref_)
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
        let Some(group) = self.optional_group(args)? else {
            return Ok(Term(Repr::Nil));
        };
        let pids = self
            .handle
            .get_members(group)
            .map_err(|e| Self::host_err(e).into_exception())?;
        Ok(etf_pids_to_dream_list(pids))
    }

    /// `pg:get_local_members(Scope, Group) -> [pid()]` -- members on this node.
    ///
    /// OTP reference: `pg.erl::get_local_members/2` lines 380-398.
    fn bif_get_local_members(&self, args: &[Term]) -> Result<Term, Exception> {
        debug_assert_eq!(args.len(), 2, "pg:get_local_members/2 needs exactly 2 args");
        let Some(group) = self.optional_group(args)? else {
            return Ok(Term(Repr::Nil));
        };
        let pids = self
            .handle
            .get_local_members(group)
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
        extract_scope_atom(&args[0]).map_err(|e| match e {
            PgBifError::ScopeNotAtom => PgBifError::ScopeNotAtomFunctionClause.into_exception(),
            other => other.into_exception(),
        })?;
        let groups = self
            .handle
            .which_groups()
            .map_err(|e| Self::host_err(e).into_exception())?;
        etf_groups_to_dream_list(groups, &self.atom_table).map_err(PgBifError::into_exception)
    }

    // -----------------------------------------------------------------------
    // helpers
    // -----------------------------------------------------------------------

    /// Shared `get_members` / `get_local_members` argument handling: a non-atom
    /// Scope yields `Ok(None)` (the caller returns `[]`), an atom Scope decodes
    /// the group into ETF. Mirrors OTP's guard-free `try`/`catch` behaviour.
    fn optional_group(&self, args: &[Term]) -> Result<Option<erly_etf::Term>, Exception> {
        if !matches!(&args[0].0, Repr::Atom(_)) {
            return Ok(None);
        }
        let group = dream_to_etf_group(&args[1]).map_err(PgBifError::into_exception)?;
        Ok(Some(group))
    }
}

/// The `ok` result atom.
fn ok_atom() -> Term {
    atom("ok")
}

/// Build an interner-free atom result term (`ok`, `false`, `not_joined`).
fn atom(name: &str) -> Term {
    Term(Repr::Atom(dreamvm_term::AtomIndex::pack(
        erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static result atom"),
        0,
        0,
    )))
}

/// Convert a single `erly_etf::Term` group key to a DREAM `Term`, interning
/// atoms into `atom_table`. Reuses `etf_groups_to_dream_list`'s element
/// converter by wrapping the single group in a one-element list and unwrapping.
fn single_etf_to_dream(etf: &erly_etf::Term, atom_table: &AtomTable) -> Result<Term, Exception> {
    let list = etf_groups_to_dream_list(vec![etf.clone()], atom_table)
        .map_err(PgBifError::into_exception)?;
    match list.into_repr() {
        Repr::Cons(cell) => Ok(cell.0),
        // An empty conversion is impossible for a one-element input, but be
        // defensive: fall back to Nil.
        _ => Ok(Term(Repr::Nil)),
    }
}
