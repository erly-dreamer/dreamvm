//! ETS BIF dispatch table.
//!
//! [`EtsBifTable`] wires the `ets:*` BIF surface into DREAM's interpreter
//! dispatch loop as a context-bearing fallback (analogous to
//! `ProcessBifTable` for process BIFs). The dispatch function type carries
//! a `&mut EtsRegistry` so BIFs can mutate ETS state at call time.
//!
//! # Why not pure BifTable?
//!
//! ETS operations require mutable access to the per-VM `EtsRegistry`. The
//! pure `BifFn = fn(&[Term]) -> Result<Term, Exception>` type does not carry
//! context. Rather than encoding ETS registry access through global state,
//! `EtsBifFn` carries an explicit `&mut EtsRegistry` parameter, matching the
//! pattern established by `ProcessBifTable` for `ProcessTable`-dependent BIFs.
//!
//! # MFA surface
//!
//! Covers the OTP `ets:*` BIFs exercised by OTP behaviours and Phoenix:
//! `new/2`, `insert/2`, `insert_new/2`, `all/0`, `lookup/2`,
//! `delete/1`, `delete/2`, `delete_object/2`, `member/2`,
//! `tab2list/1`, `first/1`, `next/2`, `last/1`, `prev/2`,
//! `info/1`, `info/2`, `select/1`, `select/2`, `select/3`,
//! `select_count/2`, `select_delete/2`, `select_replace/2`,
//! `select_reverse/1`, `select_reverse/2`, `select_reverse/3`,
//! `slot/2`,
//! `match/1`, `match/2`, `match/3`, `match_object/1`, `match_object/2`,
//! `match_object/3`,
//! `match_delete/2`, `match_spec_compile/1`, `match_spec_run/2`,
//! `lookup_element/3`, `lookup_element/4`, `give_away/3`,
//! `update_element/3`, `update_counter/3`, `whereis/1`,
//! `rename/2`, `take/2`, `safe_fixtable/2`, `setopts/2`,
//! `repair_continuation/2`, `tab2file/2`, `file2tab/1`.
//!
//! The `select/1,3` + `select_delete/2` + `match_delete/2` family unblocks
//! Phoenix.Tracker.State's CRDT (join/leave/list use `select/3` batched folds,
//! `select_delete/2`, and `match_delete/2` on every presence change).
//!
//! OTP source for each BIF is cited in `dreamvm-ets::registry`.
//!
//! # Layer
//!
//! This module lives in `dreamvm-ets` (layer 7). It is consumed by
//! `dreamvm-interp` (layer 7) via the same-layer DAG rule (ADR 0001).

use std::collections::HashMap;
use std::sync::RwLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Pid as ErlPid;

use crate::registry::{EtsRegistry, TableId, parse_table_options};
use crate::table::atom_term;

// ---------------------------------------------------------------------------
// ETS pg trace (dreamvm_ets::pg_shim)
// ---------------------------------------------------------------------------

/// Structured trace for ETS insert/lookup calls on pg-related tables.
///
/// Enable with `DREAM_LOG=dreamvm_ets::pg_shim=trace`. Emits the operation,
/// table identifier, and key. Used to diagnose whether `join_remote_update_ets`
/// in pg.erl ever fires on the receiver side of a cross-node sync cast.
///
/// Filter: only traces when the table argument is an atom whose name contains
/// "PubSub" or "pg" (case-sensitive). This avoids flooding with unrelated ETS
/// noise while capturing the Phoenix.PubSub pg scope table.
fn trace_ets_pg(op: &str, table_arg: &Term, key_arg: &Term, result_summary: Option<&str>) {
    if !tracing::enabled!(target: "dreamvm_ets::pg_shim", tracing::Level::TRACE) {
        return;
    }
    let table_name = match &table_arg.0 {
        Repr::Atom(idx) => idx.atom().as_str().to_string(),
        Repr::Int(n) => format!("tid:{n}"),
        _ => return, // non-atom, non-tid table id: skip
    };
    // Only trace tables relevant to pg / Phoenix.PubSub.
    if !table_name.contains("PubSub")
        && !table_name.contains("pg")
        && !table_name.starts_with("Elixir.")
    {
        return;
    }
    let key_repr = format!("{key_arg:?}");
    tracing::trace!(
        target: "dreamvm_ets::pg_shim",
        op,
        table = table_name.as_str(),
        key = key_repr.as_str(),
        result = result_summary,
        "ets_pg",
    );
}

// ---------------------------------------------------------------------------
// EtsBifFn
// ---------------------------------------------------------------------------

/// Function pointer type for ETS BIFs.
///
/// Carries the calling process's `ErlPid`, the argument slice, and a
/// reference to the `RwLock`-wrapped VM `EtsRegistry`.
///
/// Each BIF acquires the appropriate lock internally:
/// - Data BIFs (insert, lookup, delete_key, select, …) — `ets.read()`; the
///   per-table `Arc<RwLock<Table>>` provides the per-object lock. The
///   registry read lock is held only for the directory lookup, then dropped
///   before the per-table lock is acquired (as the `EtsRegistry` docs
///   require).
/// - Directory-mutating BIFs (new/2, delete/1, rename/2) — `ets.write()`;
///   these modify `tables`, `named`, or `next_id` and need exclusive access
///   to the directory.
///
/// This is the Chunk 3 lock discipline from
/// `docs/design/scheduler-environment-decomposition.md`: registry data ops
/// are already `&self`; only the directory needs a lock, and it is held
/// per-operation, not per-slot.
pub type EtsBifFn =
    fn(caller: &ErlPid, args: &[Term], ets: &RwLock<EtsRegistry>) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// EtsBifEntry
// ---------------------------------------------------------------------------

/// A single ETS BIF registration entry.
pub struct EtsBifEntry {
    /// Always `"ets"`.
    pub module: &'static str,
    /// The function name, e.g. `"new"`.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost.
    pub cost: u32,
    /// The BIF function pointer.
    pub func: EtsBifFn,
}

// ---------------------------------------------------------------------------
// Shim functions
// ---------------------------------------------------------------------------

fn shim_new_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let opts = parse_table_options(&args[1]).map_err(|e| e.into_exception())?;
    let named = opts.named_table;
    // new_table mutates the directory (tables, named, next_id): write lock.
    let id = ets
        .write()
        .expect("ets registry lock poisoned")
        .new_table(args[0].clone(), opts, caller.clone())
        .map_err(|e| e.into_exception())?;
    // OTP `ets:new/2` (`erl_db.c::ets_new_2`): with the `named_table`
    // option the return value is the table's atom `Name` (not the Tid);
    // without it, the return is the Tid. Callers like
    // `code_server.erl:95` `Db = ets:whereis(ets:new(?moddb, [named_table,
    // protected]))` depend on this -- ets:whereis(Tid) raises badarg
    // (whereis expects an atom name).
    if named {
        Ok(args[0].clone())
    } else {
        Ok(id.to_term())
    }
}

fn shim_insert_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    // Extract key from the tuple being inserted for the trace (first element of the tuple).
    let key_for_trace: Term = match &args[1].0 {
        Repr::Tuple(elems) if !elems.is_empty() => elems[0].clone(),
        _ => args[1].clone(),
    };
    trace_ets_pg("insert", &args[0], &key_for_trace, None);
    // insert is &self (per-table lock only): read lock.
    ets.read()
        .expect("ets registry lock poisoned")
        .insert(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())?;
    Ok(atom_term("true"))
}

fn shim_insert_new_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let inserted = ets
        .read()
        .expect("ets registry lock poisoned")
        .insert_new(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())?;
    Ok(atom_term(if inserted { "true" } else { "false" }))
}

fn shim_all_0(
    _caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let tids = ets
        .read()
        .expect("ets registry lock poisoned")
        .all_table_terms();
    // Build a proper list from the Vec<Term>.
    let mut acc = Term(Repr::Nil);
    for t in tids.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((t, acc))));
    }
    Ok(acc)
}

fn shim_lookup_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    trace_ets_pg("lookup", &args[0], &args[1], None);
    let result = ets
        .read()
        .expect("ets registry lock poisoned")
        .lookup(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())?;
    // Log result summary: found vs not-found.
    if tracing::enabled!(target: "dreamvm_ets::pg_shim", tracing::Level::TRACE) {
        let table_name = match &args[0].0 {
            Repr::Atom(idx) => idx.atom().as_str().to_string(),
            _ => String::new(),
        };
        if table_name.contains("PubSub")
            || table_name.contains("pg")
            || table_name.starts_with("Elixir.")
        {
            let is_empty = matches!(&result.0, Repr::Nil);
            tracing::trace!(
                target: "dreamvm_ets::pg_shim",
                op = "lookup-result",
                table = table_name.as_str(),
                key = ?args[1],
                is_empty,
                "ets_pg",
            );
        }
    }
    Ok(result)
}

fn shim_delete_1(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    // delete (table-destroy) removes from directory: write lock.
    ets.write()
        .expect("ets registry lock poisoned")
        .delete(&args[0], caller)
        .map_err(|e| e.into_exception())
}

fn shim_whereis_1(
    _caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    // OTP `ets_whereis_1` (`erl_db.c::ets_whereis_1`): non-atom arg ->
    // badarg; atom with no named table -> `undefined`; atom with a named
    // table -> the tid.
    let name = match &args[0].0 {
        Repr::Atom(idx) => idx.atom().as_str().to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    match ets
        .read()
        .expect("ets registry lock poisoned")
        .get_by_name(&name)
    {
        Some(arc) => {
            let id = arc.read().expect("ets table lock poisoned").id;
            Ok(TableId(id).to_term())
        }
        None => Ok(atom_term("undefined")),
    }
}

fn shim_delete_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    // delete_key removes objects within a table: &self (per-table lock only).
    ets.read()
        .expect("ets registry lock poisoned")
        .delete_key(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_delete_object_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .delete_object(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_member_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .member(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_tab2list_1(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .tab2list(&args[0], caller)
        .map_err(|e| e.into_exception())
}

fn shim_first_1(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .first(&args[0], caller)
        .map_err(|e| e.into_exception())
}

fn shim_next_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .next(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_last_1(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .last(&args[0], caller)
        .map_err(|e| e.into_exception())
}

fn shim_prev_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .prev(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_first_lookup_1(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .first_lookup(&args[0], caller)
        .map_err(|e| e.into_exception())
}

fn shim_last_lookup_1(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .last_lookup(&args[0], caller)
        .map_err(|e| e.into_exception())
}

fn shim_next_lookup_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .next_lookup(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_prev_lookup_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .prev_lookup(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_delete_all_objects_1(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .delete_all_objects(&args[0], caller)
        .map_err(|e| e.into_exception())
}

fn shim_info_1(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    // OTP `erl_db.c::ets_info_1`: when the table does not exist, return the
    // atom `undefined` (not badarg). All other errors surface as badarg.
    // OTP source: `erts_db_find_table` returns NULL -> BIF returns `am_undefined`.
    match ets
        .read()
        .expect("ets registry lock poisoned")
        .info_all(&args[0], caller)
    {
        Ok(v) => Ok(v),
        Err(crate::EtsError::NoSuchTable) => Ok(atom_term("undefined")),
        Err(e) => Err(e.into_exception()),
    }
}

fn shim_info_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let key_str = match &args[1].0 {
        Repr::Atom(idx) => idx.atom().as_str().to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // OTP `erl_db.c::ets_info_2`: when the table does not exist, return the
    // atom `undefined` (not badarg). All other errors surface as badarg.
    // OTP source: `erts_db_find_table` returns NULL -> BIF returns `am_undefined`.
    // Verified: `observer_cli_lib:render_menu/2` pattern-matches `undefined`
    // from `ets:info(schema, owner)` when mnesia is not running.
    match ets
        .read()
        .expect("ets registry lock poisoned")
        .info_item(&args[0], caller, &key_str)
    {
        Ok(v) => Ok(v),
        Err(crate::EtsError::NoSuchTable) => Ok(atom_term("undefined")),
        Err(e) => Err(e.into_exception()),
    }
}

fn shim_select_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .select(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_select_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let limit = match &args[2].0 {
        Repr::Int(n) => *n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    ets.read()
        .expect("ets registry lock poisoned")
        .select3(&args[0], caller, &args[1], limit)
        .map_err(|e| e.into_exception())
}

fn shim_select_1(
    _caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .select_continue(&args[0])
        .map_err(|e| e.into_exception())
}

fn shim_select_reverse_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .select_reverse(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_select_reverse_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let limit = match &args[2].0 {
        Repr::Int(n) => *n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    ets.read()
        .expect("ets registry lock poisoned")
        .select_reverse3(&args[0], caller, &args[1], limit)
        .map_err(|e| e.into_exception())
}

fn shim_select_reverse_1(
    _caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .select_reverse_continue(&args[0])
        .map_err(|e| e.into_exception())
}

fn shim_slot_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .slot(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_select_delete_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .select_delete(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_match_delete_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .match_delete(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_match_object_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .match_object(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_match_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .match_pattern(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_match_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let limit = match &args[2].0 {
        Repr::Int(n) => *n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    ets.read()
        .expect("ets registry lock poisoned")
        .match3(&args[0], caller, &args[1], limit)
        .map_err(|e| e.into_exception())
}

fn shim_match_1(
    _caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .match_continue(&args[0])
        .map_err(|e| e.into_exception())
}

fn shim_match_object_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let limit = match &args[2].0 {
        Repr::Int(n) => *n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    ets.read()
        .expect("ets registry lock poisoned")
        .match_object3(&args[0], caller, &args[1], limit)
        .map_err(|e| e.into_exception())
}

fn shim_match_object_1(
    _caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .match_object_continue(&args[0])
        .map_err(|e| e.into_exception())
}

fn shim_select_replace_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .select_replace(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_lookup_element_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let pos = match &args[2].0 {
        Repr::Int(n) if *n >= 1 => *n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    trace_ets_pg("lookup_element", &args[0], &args[1], None);
    let result = ets
        .read()
        .expect("ets registry lock poisoned")
        .lookup_element(&args[0], caller, args[1].clone(), pos)
        .map_err(|e| e.into_exception());
    if tracing::enabled!(target: "dreamvm_ets::pg_shim", tracing::Level::TRACE) {
        let table_name = match &args[0].0 {
            Repr::Atom(idx) => idx.atom().as_str().to_string(),
            _ => String::new(),
        };
        if table_name.contains("PubSub")
            || table_name.contains("pg")
            || table_name.starts_with("Elixir.")
        {
            match &result {
                Ok(v) => tracing::trace!(
                    target: "dreamvm_ets::pg_shim",
                    op = "lookup_element-result",
                    table = table_name.as_str(),
                    key = ?args[1],
                    ok = ?v,
                    "ets_pg",
                ),
                Err(e) => tracing::trace!(
                    target: "dreamvm_ets::pg_shim",
                    op = "lookup_element-result",
                    table = table_name.as_str(),
                    key = ?args[1],
                    err = ?e,
                    "ets_pg",
                ),
            }
        }
    }
    result
}

fn shim_lookup_element_default_4(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    let pos = match &args[2].0 {
        Repr::Int(n) if *n >= 1 => *n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    trace_ets_pg("lookup_element_default", &args[0], &args[1], None);
    let result = ets
        .read()
        .expect("ets registry lock poisoned")
        .lookup_element_default(&args[0], caller, args[1].clone(), pos, args[3].clone())
        .map_err(|e| e.into_exception());
    if tracing::enabled!(target: "dreamvm_ets::pg_shim", tracing::Level::TRACE) {
        let table_name = match &args[0].0 {
            Repr::Atom(idx) => idx.atom().as_str().to_string(),
            _ => String::new(),
        };
        if table_name.contains("PubSub")
            || table_name.contains("pg")
            || table_name.starts_with("Elixir.")
        {
            match &result {
                Ok(v) => tracing::trace!(
                    target: "dreamvm_ets::pg_shim",
                    op = "lookup_element_default-result",
                    table = table_name.as_str(),
                    key = ?args[1],
                    pos,
                    ok = ?v,
                    "ets_pg",
                ),
                Err(e) => tracing::trace!(
                    target: "dreamvm_ets::pg_shim",
                    op = "lookup_element_default-result",
                    table = table_name.as_str(),
                    key = ?args[1],
                    pos,
                    err = ?e,
                    "ets_pg",
                ),
            }
        }
    }
    result
}

fn shim_give_away_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let new_owner = match &args[1].0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // give_away is &self (only mutates per-table owner field): read lock.
    ets.read()
        .expect("ets registry lock poisoned")
        .give_away(&args[0], caller, new_owner, args[2].clone())
        .map_err(|e| e.into_exception())
}

fn shim_update_element_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.read()
        .expect("ets registry lock poisoned")
        .update_element(&args[0], caller, args[1].clone(), &args[2])
        .map_err(|e| e.into_exception())
}

fn shim_update_counter_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.read()
        .expect("ets registry lock poisoned")
        .update_counter(&args[0], caller, args[1].clone(), &args[2], None)
        .map_err(|e| e.into_exception())
}

fn shim_select_count_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .select_count(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_rename_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    // rename mutates the named directory index: write lock.
    ets.write()
        .expect("ets registry lock poisoned")
        .rename(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_take_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .take(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_safe_fixtable_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .safe_fixtable(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_setopts_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    // setopts is &self (only mutates per-table fields): read lock.
    ets.read()
        .expect("ets registry lock poisoned")
        .setopts(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_match_spec_compile_1(
    _caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .match_spec_compile(&args[0])
        .map_err(|e| e.into_exception())
}

fn shim_match_spec_run_2(
    _caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .match_spec_run(&args[0], &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_repair_continuation_2(
    _caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .repair_continuation(&args[0], &args[1])
        .map_err(|e| e.into_exception())
}

// ---------------------------------------------------------------------------
// ets:tab2file/2  (v0.6-IN, DREAM-native format)
// ---------------------------------------------------------------------------
//
// OTP's `tab2file/2` writes to a `disk_log` file with a proprietary format.
// DREAM ships a simplified format: a single ETF-encoded `{tab2file, Info, Objects}`
// tuple written via `term_to_binary`, prefixed with a 4-byte magic header and
// a 4-byte length.
//
// DREAM format: `<<16#44455453:32, Len:32, ETF/binary>>`
//   where ETF = `term_to_binary({tab2file_v1, Info, Objects})`.
//   `Info` is the `ets:info(Table)` keyword list.
//   `Objects` is `ets:tab2list(Table)` as a list of tuples.
//
// This format is NOT compatible with OTP's `tab2file` output. It is a
// DREAM-only serialisation intended for warm-cache scripts and operator use.
// Code that depends on OTP's exact disk_log format will not interoperate.
//
// OTP source: `lib/stdlib/src/ets.erl` `tab2file/2,3` (pure Erlang using disk_log).
// DREAM note: OTP's format requires disk_log + complex option handling; v0.6-IN
// as a simplified but functional alternative.

const TAB2FILE_MAGIC: u32 = 0x44455453; // "DETS" (DREAM ETS)

fn term_to_file_bytes(term: &Term) -> Result<Vec<u8>, Exception> {
    use dreamvm_etf::term_to_binary;
    term_to_binary(term).map_err(|_| Exception::badarg_no_interner())
}

fn file_bytes_to_term(bytes: &[u8]) -> Result<Term, Exception> {
    use dreamvm_etf::binary_to_term;
    binary_to_term(bytes).map_err(|_| Exception::badarg_no_interner())
}

fn flatten_charlist_or_binary(t: &Term) -> Option<String> {
    match &t.0 {
        Repr::Binary(b) => std::str::from_utf8(b).ok().map(str::to_owned),
        Repr::Nil | Repr::Cons(_) => {
            // Charlist: collect integer chars.
            let mut chars = Vec::new();
            let mut cur = t;
            loop {
                match &cur.0 {
                    Repr::Nil => break,
                    Repr::Cons(cell) => {
                        let (h, tail) = cell.as_ref();
                        match &h.0 {
                            Repr::Int(n) if (0..=127).contains(n) => chars.push(*n as u8),
                            _ => return None,
                        }
                        cur = tail;
                    }
                    _ => return None,
                }
            }
            std::str::from_utf8(&chars).ok().map(str::to_owned)
        }
        _ => None,
    }
}

fn shim_tab2file_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);

    // Parse the filename argument.
    let filename =
        flatten_charlist_or_binary(&args[1]).ok_or_else(Exception::badarg_no_interner)?;

    // Get table info and objects. info_all and tab2list are &self: read lock.
    let reg = ets.read().expect("ets registry lock poisoned");
    let info_term = reg
        .info_all(&args[0], caller)
        .map_err(|e| e.into_exception())?;
    let objects_term = reg
        .tab2list(&args[0], caller)
        .map_err(|e| e.into_exception())?;
    drop(reg);

    // Build {tab2file_v1, Info, Objects}
    let tag = atom_term("tab2file_v1");
    let payload = Term(Repr::Tuple(Box::new(vec![tag, info_term, objects_term])));

    // Encode to ETF bytes.
    let etf_bytes = term_to_file_bytes(&payload)?;

    // Build the file content: magic(4) + len(4) + etf.
    let len = etf_bytes.len() as u32;
    let mut file_content = Vec::with_capacity(8 + etf_bytes.len());
    file_content.extend_from_slice(&TAB2FILE_MAGIC.to_be_bytes());
    file_content.extend_from_slice(&len.to_be_bytes());
    file_content.extend_from_slice(&etf_bytes);

    // Write to disk.
    std::fs::write(&filename, &file_content).map_err(|e| {
        static FILE_ERROR: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let reason_atom = FILE_ERROR
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(e.to_string().as_bytes())
                    .unwrap_or_else(|_| erly_symbols::Atom::from_utf8(b"file_error").unwrap())
            })
            .clone();
        // OTP: {error, Reason}
        let err_pair = Term(Repr::Tuple(Box::new(vec![
            atom_term("error"),
            Term::atom(reason_atom),
        ])));
        Exception::error(err_pair)
    })?;

    Ok(atom_term("ok"))
}

// ---------------------------------------------------------------------------
// ets:file2tab/1  (v0.6-IN, DREAM-native format reader)
// ---------------------------------------------------------------------------
//
// Reads a file created by DREAM's `tab2file/2`. Creates a new ETS table,
// inserts all objects, and returns `{ok, Table}`.
//
// Returns `{error, Reason}` if the file is malformed or missing.
//
// OTP source: `lib/stdlib/src/ets.erl` `file2tab/1,2` (pure Erlang using disk_log).

fn shim_file2tab_1(
    caller: &ErlPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);

    let filename =
        flatten_charlist_or_binary(&args[0]).ok_or_else(Exception::badarg_no_interner)?;

    // Read the file.
    let file_content = std::fs::read(&filename)
        .map_err(|_| {
            Term(Repr::Tuple(Box::new(vec![
                atom_term("error"),
                atom_term("enoent"),
            ])))
        })
        .map_err(|_| {
            let err_pair = Term(Repr::Tuple(Box::new(vec![
                atom_term("error"),
                atom_term("enoent"),
            ])));
            Exception::error(err_pair)
        })?;

    if file_content.len() < 8 {
        let err = Term(Repr::Tuple(Box::new(vec![
            atom_term("error"),
            atom_term("badfile"),
        ])));
        return Err(Exception::error(err));
    }

    // Check magic.
    let magic = u32::from_be_bytes(file_content[0..4].try_into().unwrap());
    if magic != TAB2FILE_MAGIC {
        let err = Term(Repr::Tuple(Box::new(vec![
            atom_term("error"),
            atom_term("badfile"),
        ])));
        return Err(Exception::error(err));
    }

    let len = u32::from_be_bytes(file_content[4..8].try_into().unwrap()) as usize;
    if file_content.len() < 8 + len {
        let err = Term(Repr::Tuple(Box::new(vec![
            atom_term("error"),
            atom_term("badfile"),
        ])));
        return Err(Exception::error(err));
    }

    // Decode the payload.
    let payload = file_bytes_to_term(&file_content[8..8 + len]).map_err(|_| {
        let err = Term(Repr::Tuple(Box::new(vec![
            atom_term("error"),
            atom_term("badfile"),
        ])));
        Exception::error(err)
    })?;

    // Decode {tab2file_v1, Info, Objects}.
    let (info_term, objects_term) = match &payload.0 {
        Repr::Tuple(elems) if elems.len() == 3 => match &elems[0].0 {
            Repr::Atom(a) if a.atom().as_str() == "tab2file_v1" => {
                (elems[1].clone(), elems[2].clone())
            }
            _ => {
                let err = Term(Repr::Tuple(Box::new(vec![
                    atom_term("error"),
                    atom_term("badfile"),
                ])));
                return Err(Exception::error(err));
            }
        },
        _ => {
            let err = Term(Repr::Tuple(Box::new(vec![
                atom_term("error"),
                atom_term("badfile"),
            ])));
            return Err(Exception::error(err));
        }
    };

    // Rebuild the full option set from the captured `ets:info/1` snapshot so
    // the restored table preserves type, protection, named_table, keypos, and
    // the concurrency flags -- matching OTP's file2tab round-trip fidelity.
    let (table_name, opts_term) = build_opts_from_info(&info_term);

    // Create a new table with the restored options.
    use crate::registry::parse_table_options;
    let table_opts = parse_table_options(&opts_term).map_err(|e| e.into_exception())?;
    // new_table mutates the directory: write lock, then release before inserts.
    let tid = ets
        .write()
        .expect("ets registry lock poisoned")
        .new_table(table_name.clone(), table_opts, caller.clone())
        .map_err(|e| e.into_exception())?;
    let tid_term = tid.to_term();

    // Insert all objects. insert is &self (per-table lock only): read lock.
    let reg = ets.read().expect("ets registry lock poisoned");
    let mut cur = &objects_term;
    loop {
        match &cur.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let (obj, tail) = cell.as_ref();
                reg.insert(&tid_term, caller, obj.clone())
                    .map_err(|e| e.into_exception())?;
                cur = tail;
            }
            _ => {
                let err = Term(Repr::Tuple(Box::new(vec![
                    atom_term("error"),
                    atom_term("badfile"),
                ])));
                return Err(Exception::error(err));
            }
        }
    }
    drop(reg);

    Ok(Term(Repr::Tuple(Box::new(vec![atom_term("ok"), tid_term]))))
}

/// Look up a `{key, Value}` pair in an `ets:info/1` keyword list.
fn info_lookup<'a>(info: &'a Term, key: &str) -> Option<&'a Term> {
    let mut cur = info;
    loop {
        match &cur.0 {
            Repr::Cons(cell) => {
                let (item, tail) = cell.as_ref();
                if let Repr::Tuple(pair) = &item.0
                    && pair.len() == 2
                    && let Repr::Atom(k) = &pair[0].0
                    && k.atom().as_str() == key
                {
                    return Some(&pair[1]);
                }
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Returns `true` if the info value at `key` is the atom `true`.
fn info_flag(info: &Term, key: &str) -> bool {
    matches!(info_lookup(info, key).map(|v| &v.0),
        Some(Repr::Atom(a)) if a.atom().as_str() == "true")
}

/// Reconstruct the table name and a full `ets:new/2` options term from a
/// captured `ets:info/1` keyword list, so `file2tab/1` restores the table
/// shape (type, protection, named_table, keypos, concurrency flags) rather
/// than collapsing every table to a bare `set`.
///
/// OTP's `file2tab` preserves these across the round trip -- a local OTP 29.0.1
/// round trip restored `ordered_set`, `named_table`, `public`, `keypos = 2`,
/// and `read/write_concurrency = true`. DREAM mirrors that fidelity for its
/// own (non-OTP-format) tab2file payload.
fn build_opts_from_info(info: &Term) -> (Term, Term) {
    let name = info_lookup(info, "name")
        .cloned()
        .unwrap_or_else(|| atom_term("ets_table"));

    let type_atom = match info_lookup(info, "type").map(|v| &v.0) {
        Some(Repr::Atom(t)) => match t.atom().as_str() {
            "ordered_set" => atom_term("ordered_set"),
            "bag" => atom_term("bag"),
            "duplicate_bag" => atom_term("duplicate_bag"),
            _ => atom_term("set"),
        },
        _ => atom_term("set"),
    };

    let protection = match info_lookup(info, "protection").map(|v| &v.0) {
        Some(Repr::Atom(p)) => match p.atom().as_str() {
            "private" => atom_term("private"),
            "public" => atom_term("public"),
            _ => atom_term("protected"),
        },
        // OTP's default protection is `protected`.
        _ => atom_term("protected"),
    };

    let mut opts: Vec<Term> = vec![type_atom, protection];

    if info_flag(info, "named_table") {
        opts.push(atom_term("named_table"));
    }
    if info_flag(info, "read_concurrency") {
        opts.push(Term(Repr::Tuple(Box::new(vec![
            atom_term("read_concurrency"),
            atom_term("true"),
        ]))));
    }
    if info_flag(info, "write_concurrency") {
        opts.push(Term(Repr::Tuple(Box::new(vec![
            atom_term("write_concurrency"),
            atom_term("true"),
        ]))));
    }
    if info_flag(info, "decentralized_counters") {
        opts.push(Term(Repr::Tuple(Box::new(vec![
            atom_term("decentralized_counters"),
            atom_term("true"),
        ]))));
    }
    if let Some(Repr::Int(n)) = info_lookup(info, "keypos").map(|v| &v.0) {
        opts.push(Term(Repr::Tuple(Box::new(vec![
            atom_term("keypos"),
            Term(Repr::Int(*n)),
        ]))));
    }

    (name, list_from_vec(opts))
}

/// Build a proper Erlang list term from a `Vec<Term>`.
fn list_from_vec(items: Vec<Term>) -> Term {
    let mut acc = Term(Repr::Nil);
    for item in items.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((item, acc))));
    }
    acc
}

// ---------------------------------------------------------------------------
// ETS_BIF_REGISTRY
// ---------------------------------------------------------------------------

/// Static ETS BIF registry: 53 regular `ets:*/N` BIFs covering the OTP `ets:*`
/// surface needed for OTP-behaviour and Phoenix acceptance (the 2 higher-order
/// BIFs `foldl/3` / `foldr/3` live in `ETS_HO_BIF_REGISTRY`). Includes the
/// `select/1,3` + `select_delete/2` + `match_delete/2` family that
/// Phoenix.Tracker.State requires, the paginated `match/1,3` +
/// `match_object/1,3` continuation variants and `select_replace/2`, plus
/// `select_count/2`, `select_reverse/1,2,3`, `slot/2`, `rename/2`,
/// `take/2`, `safe_fixtable/2`, `setopts/2`, `match_spec_compile/1`,
/// `match_spec_run/2`, `repair_continuation/2`, `tab2file/2`, `file2tab/1`,
/// and the OTP-25 combined iterate+lookup family `first_lookup/1`,
/// `last_lookup/1`, `next_lookup/2`, `prev_lookup/2` plus
/// `delete_all_objects/1`).
///
/// Reduction costs:
/// - Table-structural ops (new/delete-table): 10.
/// - Key-access (insert, lookup, member, delete-key): 5.
/// - Iteration / scan ops (tab2list, select, match_object, match): 20.
/// - Navigation (first, next, last, prev): 5.
/// - Admin (info, give_away): 5.
/// - Update ops (update_element, update_counter): 5.
pub static ETS_BIF_REGISTRY: &[EtsBifEntry] = &[
    EtsBifEntry {
        module: "ets",
        function: "new",
        arity: 2,
        cost: 10,
        func: shim_new_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "insert",
        arity: 2,
        cost: 5,
        func: shim_insert_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "insert_new",
        arity: 2,
        cost: 5,
        func: shim_insert_new_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "all",
        arity: 0,
        cost: 5,
        func: shim_all_0,
    },
    EtsBifEntry {
        module: "ets",
        function: "lookup",
        arity: 2,
        cost: 5,
        func: shim_lookup_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "delete",
        arity: 1,
        cost: 10,
        func: shim_delete_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "delete",
        arity: 2,
        cost: 5,
        func: shim_delete_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "delete_object",
        arity: 2,
        cost: 5,
        func: shim_delete_object_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "member",
        arity: 2,
        cost: 5,
        func: shim_member_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "tab2list",
        arity: 1,
        cost: 20,
        func: shim_tab2list_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "first",
        arity: 1,
        cost: 5,
        func: shim_first_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "next",
        arity: 2,
        cost: 5,
        func: shim_next_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "last",
        arity: 1,
        cost: 5,
        func: shim_last_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "prev",
        arity: 2,
        cost: 5,
        func: shim_prev_2,
    },
    // OTP 25+ combined iterate+lookup family: return {Key, [Object]} (or
    // '$end_of_table') in one pass. ets.erl first_lookup/1, last_lookup/1,
    // next_lookup/2, prev_lookup/2.
    EtsBifEntry {
        module: "ets",
        function: "first_lookup",
        arity: 1,
        cost: 5,
        func: shim_first_lookup_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "last_lookup",
        arity: 1,
        cost: 5,
        func: shim_last_lookup_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "next_lookup",
        arity: 2,
        cost: 5,
        func: shim_next_lookup_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "prev_lookup",
        arity: 2,
        cost: 5,
        func: shim_prev_lookup_2,
    },
    // ets:delete_all_objects/1 -- clear all objects, keep the table.
    // OTP routes the public BIF through ets:internal_delete_all/2; DREAM
    // exposes the public arity directly (Table::clear). Cost mirrors a
    // table-structural op since it touches the whole backing store.
    EtsBifEntry {
        module: "ets",
        function: "delete_all_objects",
        arity: 1,
        cost: 10,
        func: shim_delete_all_objects_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "info",
        arity: 1,
        cost: 5,
        func: shim_info_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "info",
        arity: 2,
        cost: 5,
        func: shim_info_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "select",
        arity: 2,
        cost: 20,
        func: shim_select_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "select",
        arity: 3,
        cost: 20,
        func: shim_select_3,
    },
    EtsBifEntry {
        module: "ets",
        function: "select",
        arity: 1,
        cost: 20,
        func: shim_select_1,
    },
    // ets:select_reverse/2,3,1 -- reverse-ordered match-spec traversal.
    // For ordered_set: yields objects in descending key order.
    // For set/bag/duplicate_bag: identical result to select/2,3,1.
    // OTP source: lib/stdlib/src/ets.erl lines 1937, 1970, 2003.
    EtsBifEntry {
        module: "ets",
        function: "select_reverse",
        arity: 2,
        cost: 20,
        func: shim_select_reverse_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "select_reverse",
        arity: 3,
        cost: 20,
        func: shim_select_reverse_3,
    },
    EtsBifEntry {
        module: "ets",
        function: "select_reverse",
        arity: 1,
        cost: 20,
        func: shim_select_reverse_1,
    },
    // ets:slot/2 -- slot-indexed table access (debugging / mnesia traversal).
    // OTP source: lib/stdlib/src/ets.erl line 2053; erl_db.c::ets_slot_2 (3739).
    EtsBifEntry {
        module: "ets",
        function: "slot",
        arity: 2,
        cost: 5,
        func: shim_slot_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "select_delete",
        arity: 2,
        cost: 20,
        func: shim_select_delete_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "match_delete",
        arity: 2,
        cost: 20,
        func: shim_match_delete_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "match_object",
        arity: 2,
        cost: 20,
        func: shim_match_object_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "match",
        arity: 2,
        cost: 20,
        func: shim_match_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "match",
        arity: 3,
        cost: 20,
        func: shim_match_3,
    },
    EtsBifEntry {
        module: "ets",
        function: "match",
        arity: 1,
        cost: 20,
        func: shim_match_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "match_object",
        arity: 3,
        cost: 20,
        func: shim_match_object_3,
    },
    EtsBifEntry {
        module: "ets",
        function: "match_object",
        arity: 1,
        cost: 20,
        func: shim_match_object_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "select_replace",
        arity: 2,
        cost: 20,
        func: shim_select_replace_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "lookup_element",
        arity: 3,
        cost: 5,
        func: shim_lookup_element_3,
    },
    EtsBifEntry {
        module: "ets",
        function: "lookup_element",
        arity: 4,
        cost: 5,
        func: shim_lookup_element_default_4,
    },
    EtsBifEntry {
        module: "ets",
        function: "give_away",
        arity: 3,
        cost: 10,
        func: shim_give_away_3,
    },
    EtsBifEntry {
        module: "ets",
        function: "update_element",
        arity: 3,
        cost: 5,
        func: shim_update_element_3,
    },
    EtsBifEntry {
        module: "ets",
        function: "update_counter",
        arity: 3,
        cost: 5,
        func: shim_update_counter_3,
    },
    EtsBifEntry {
        module: "ets",
        function: "whereis",
        arity: 1,
        cost: 5,
        func: shim_whereis_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "select_count",
        arity: 2,
        cost: 20,
        func: shim_select_count_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "rename",
        arity: 2,
        cost: 10,
        func: shim_rename_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "take",
        arity: 2,
        cost: 5,
        func: shim_take_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "safe_fixtable",
        arity: 2,
        cost: 5,
        func: shim_safe_fixtable_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "setopts",
        arity: 2,
        cost: 5,
        func: shim_setopts_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "match_spec_compile",
        arity: 1,
        cost: 10,
        func: shim_match_spec_compile_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "match_spec_run",
        arity: 2,
        cost: 20,
        func: shim_match_spec_run_2,
    },
    EtsBifEntry {
        module: "ets",
        function: "repair_continuation",
        arity: 2,
        cost: 5,
        func: shim_repair_continuation_2,
    },
    // ets:tab2file/2 -- serialize table to disk (DREAM-native ETF format).
    // OTP: lib/stdlib/src/ets.erl tab2file/2 (uses disk_log). DREAM uses a
    // simplified ETF-based format; see shim_tab2file_2 for the format spec.
    EtsBifEntry {
        module: "ets",
        function: "tab2file",
        arity: 2,
        cost: 50,
        func: shim_tab2file_2,
    },
    // ets:file2tab/1 -- restore table from disk (DREAM-native ETF format).
    // Pairs with tab2file/2 above. Returns {ok, Tab} or {error, Reason}.
    EtsBifEntry {
        module: "ets",
        function: "file2tab",
        arity: 1,
        cost: 50,
        func: shim_file2tab_1,
    },
];

// ---------------------------------------------------------------------------
// EtsBifTable
// ---------------------------------------------------------------------------

/// Runtime ETS BIF dispatch table.
///
/// Built once at VM startup from [`ETS_BIF_REGISTRY`]. Maps `(function, arity)`
/// pairs to registry indices. The module is always `"ets"` and can be elided
/// from the key.
///
/// Callers must check `module == "ets"` before calling `lookup`. The dispatch
/// index is an opaque `usize`; pass it directly to `dispatch`.
pub struct EtsBifTable {
    by_fa: HashMap<(String, u32), usize>,
}

impl EtsBifTable {
    /// Build from [`ETS_BIF_REGISTRY`].
    pub fn new() -> Self {
        let mut by_fa = HashMap::with_capacity(ETS_BIF_REGISTRY.len());
        for (idx, entry) in ETS_BIF_REGISTRY.iter().enumerate() {
            let key = (entry.function.to_string(), entry.arity);
            let existing = by_fa.insert(key, idx);
            debug_assert!(
                existing.is_none(),
                "duplicate ETS BIF: ets:{}/{} at index {idx}",
                entry.function,
                entry.arity,
            );
        }
        Self { by_fa }
    }

    /// Look up an ETS BIF by function name and arity.
    ///
    /// Returns `Some(idx)` if registered, `None` otherwise. Callers must
    /// confirm `module == "ets"` before calling this.
    pub fn lookup(&self, function: &str, arity: u32) -> Option<usize> {
        self.by_fa.get(&(function.to_string(), arity)).copied()
    }

    /// Dispatch an ETS BIF call.
    ///
    /// Invokes `ETS_BIF_REGISTRY[idx].func` with `caller`, `args`, and
    /// the mutable `EtsRegistry`. Panics if `idx` is out of range (a
    /// programming error; the interpreter only passes valid indices).
    pub fn dispatch(
        &self,
        idx: usize,
        caller: &ErlPid,
        args: &[Term],
        ets: &RwLock<EtsRegistry>,
    ) -> Result<Term, Exception> {
        let entry = ETS_BIF_REGISTRY.get(idx).unwrap_or_else(|| {
            panic!(
                "EtsBifTable index {idx} out of range (registry len {})",
                ETS_BIF_REGISTRY.len()
            )
        });
        (entry.func)(caller, args, ets)
    }
}

impl Default for EtsBifTable {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// EtsHoBifEntry / EtsHoBifTable
//
// Higher-order ETS BIFs: ets:foldl/3 and ets:foldr/3.
//
// These BIFs take a fun argument and call it via `BifProcess::apply_fun`. The
// fold is split in two: the caller snapshots the table's objects (holding the
// `&EtsRegistry` borrow) via `EtsRegistry::snapshot_foldl`/`snapshot_foldr`,
// releases that borrow, then calls `EtsHoBifTable::fold::<P>` with the full
// process context (the `BifProcess::Ctx` GAT) so the fold fun can re-enter the
// dispatch loop and reach other ETS ops, spawn/send/self, etc. `dispatch` is
// generic over `P` (not `dyn`) so it can name `P::Ctx<'_>`; the registry holds
// metadata + a `FoldKind` tag rather than `fn` pointers (which cannot be
// generic).
//
// OTP citations:
// - ets:foldl/3: lib/stdlib/src/ets.erl lines 2487-2508.
// - ets:foldr/3: lib/stdlib/src/ets.erl lines 2529-2550.
// ---------------------------------------------------------------------------

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::{BifReturn, EtsFoldKind};

/// Which fold direction an ETS HO BIF entry performs.
///
/// The two HO ETS BIFs (`foldl/3`, `foldr/3`) differ only in iteration
/// order; both snapshot the table up front and then fold the owned Vec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldKind {
    /// `ets:foldl/3` -- forward iteration order.
    Left,
    /// `ets:foldr/3` -- reverse iteration order.
    Right,
}

/// A single higher-order ETS BIF registration entry.
///
/// HO ETS BIFs cannot be stored as plain `fn` pointers: the dispatch is
/// generic over the concrete `P: BifProcess` (so it can name `P::Ctx<'_>`
/// without type erasure), and Rust function pointers cannot be generic.
/// Each entry instead carries the metadata plus a [`FoldKind`] tag the
/// generic dispatch matches on.
pub struct EtsHoBifEntry {
    /// Always `"ets"`.
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost.
    pub cost: u32,
    /// Which fold direction this entry performs.
    pub kind: FoldKind,
}

// ---------------------------------------------------------------------------
// ETS_HO_BIF_REGISTRY
// ---------------------------------------------------------------------------

/// Static higher-order ETS BIF registry.
///
/// Contains `ets:foldl/3` and `ets:foldr/3`: the two ETS BIFs that require
/// `BifProcess::apply_fun` for fun application.
pub static ETS_HO_BIF_REGISTRY: &[EtsHoBifEntry] = &[
    EtsHoBifEntry {
        module: "ets",
        function: "foldl",
        arity: 3,
        cost: 20,
        kind: FoldKind::Left,
    },
    EtsHoBifEntry {
        module: "ets",
        function: "foldr",
        arity: 3,
        cost: 20,
        kind: FoldKind::Right,
    },
];

// ---------------------------------------------------------------------------
// EtsHoBifTable
// ---------------------------------------------------------------------------

/// Runtime higher-order ETS BIF dispatch table.
///
/// Built once at VM startup from [`ETS_HO_BIF_REGISTRY`]. Maps `(function, arity)`
/// pairs to registry indices. The module is always `"ets"` and can be elided
/// from the key.
///
/// Callers must check `module == "ets"` before calling `lookup`. The dispatch
/// index is an opaque `usize`; pass it directly to `dispatch`.
pub struct EtsHoBifTable {
    by_fa: HashMap<(String, u32), usize>,
}

impl EtsHoBifTable {
    /// Build from [`ETS_HO_BIF_REGISTRY`].
    pub fn new() -> Self {
        let mut by_fa = HashMap::with_capacity(ETS_HO_BIF_REGISTRY.len());
        for (idx, entry) in ETS_HO_BIF_REGISTRY.iter().enumerate() {
            let key = (entry.function.to_string(), entry.arity);
            let existing = by_fa.insert(key, idx);
            debug_assert!(
                existing.is_none(),
                "duplicate ETS HO-BIF: ets:{}/{} at index {idx}",
                entry.function,
                entry.arity,
            );
        }
        Self { by_fa }
    }

    /// Look up an ETS HO-BIF by function name and arity.
    ///
    /// Returns `Some(idx)` if registered, `None` otherwise. Callers must
    /// confirm `module == "ets"` before calling this.
    pub fn lookup(&self, function: &str, arity: u32) -> Option<usize> {
        self.by_fa.get(&(function.to_string(), arity)).copied()
    }

    /// The [`FoldKind`] for a resolved registry index.
    ///
    /// Callers use this to take the correctly-ordered snapshot from the
    /// `EtsRegistry` *before* invoking [`EtsHoBifTable::fold`], so the
    /// registry borrow is released before the fold fun re-enters dispatch.
    /// Panics if `idx` is out of range (a programming error).
    pub fn kind(&self, idx: usize) -> FoldKind {
        ETS_HO_BIF_REGISTRY
            .get(idx)
            .unwrap_or_else(|| {
                panic!(
                    "EtsHoBifTable index {idx} out of range (registry len {})",
                    ETS_HO_BIF_REGISTRY.len()
                )
            })
            .kind
    }

    /// Fold a pre-computed object snapshot, calling `Fun(Object, Acc)`.
    ///
    /// `args` is the original `[Fun, Acc0, TableId]` slice; `objects` is the
    /// snapshot the caller took via `EtsRegistry::snapshot_foldl` /
    /// `snapshot_foldr` (matching the entry's [`FoldKind`]). Splitting the
    /// snapshot from the fold lets the caller drop its `&EtsRegistry` borrow
    /// before the fold fun runs, so the fun can re-enter the dispatch loop
    /// with the full `ProcessBifCtx` (the `BifProcess::Ctx` GAT) and reach
    /// `spawn`/`send`/`self`/other ETS ops without aliasing the table.
    ///
    /// Generic over `P` (not `dyn`) because naming `P::Ctx<'_>` requires the
    /// concrete process type; the `#[bif]` dispatch path monomorphizes this
    /// at the interp call site where `P` is known.
    /// Fold a pre-computed object snapshot, calling `Fun(Object, Acc)`.
    ///
    /// (#54 chunk 5) Returns `BifReturn::ApplyFunCall { cont }` when running
    /// inside a real interpreter (trap+resume path), or `BifReturn::Term(acc)`
    /// when all objects have been processed synchronously (stub processes).
    ///
    /// `args` is the original `[Fun, Acc0, TableId]` slice; `objects` is the
    /// pre-ordered snapshot; `fold_kind` is the traversal direction (from the
    /// registry entry's `FoldKind`, mapped to `EtsFoldKind` for the continuation).
    pub fn fold<P: BifProcess + ?Sized>(
        &self,
        proc: &mut P,
        ctx: Option<&mut P::Ctx<'_>>,
        args: &[Term],
        objects: Vec<Term>,
        fold_kind: EtsFoldKind,
    ) -> Result<BifReturn, Exception> {
        debug_assert_eq!(args.len(), 3);
        crate::registry::fold_objects(proc, ctx, &args[0], args[1].clone(), objects, fold_kind)
            .map_err(|e| e.into_exception())
    }
}

impl Default for EtsHoBifTable {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // ETS_BIF_REGISTRY coverage
    // -----------------------------------------------------------------------

    #[test]
    fn registry_has_exactly_53_entries() {
        // 53 BIFs: new/2, insert/2, insert_new/2, all/0, lookup/2,
        // delete/1, delete/2, delete_object/2, member/2, tab2list/1,
        // first/1, next/2, last/1, prev/2, first_lookup/1, last_lookup/1,
        // next_lookup/2, prev_lookup/2, delete_all_objects/1, info/1,
        // info/2, select/2, select/3, select/1, select_reverse/2,
        // select_reverse/3, select_reverse/1, slot/2, select_delete/2,
        // match_delete/2, match_object/2, match_object/3, match_object/1,
        // match/2, match/3, match/1, select_replace/2, lookup_element/3,
        // lookup_element/4, give_away/3, update_element/3, update_counter/3,
        // whereis/1, select_count/2, rename/2, take/2, safe_fixtable/2,
        // setopts/2, match_spec_compile/1, match_spec_run/2,
        // repair_continuation/2, tab2file/2, file2tab/1.
        assert_eq!(
            ETS_BIF_REGISTRY.len(),
            53,
            "ETS_BIF_REGISTRY must contain exactly 53 entries"
        );
    }

    #[test]
    fn all_registry_entries_have_module_ets() {
        for entry in ETS_BIF_REGISTRY {
            assert_eq!(
                entry.module, "ets",
                "every EtsBifEntry must have module = \"ets\" (got \"{}\" for function \"{}\")",
                entry.module, entry.function,
            );
        }
    }

    // -----------------------------------------------------------------------
    // EtsBifTable lookup
    // -----------------------------------------------------------------------

    #[test]
    fn lookup_new_2_resolves() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("new", 2).is_some(),
            "ets:new/2 must resolve in EtsBifTable"
        );
    }

    #[test]
    fn lookup_insert_2_resolves() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("insert", 2).is_some(),
            "ets:insert/2 must resolve"
        );
    }

    #[test]
    fn lookup_lookup_2_resolves() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("lookup", 2).is_some(),
            "ets:lookup/2 must resolve"
        );
    }

    #[test]
    fn lookup_delete_1_resolves() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("delete", 1).is_some(),
            "ets:delete/1 must resolve"
        );
    }

    #[test]
    fn lookup_delete_2_resolves() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("delete", 2).is_some(),
            "ets:delete/2 must resolve"
        );
    }

    #[test]
    fn lookup_member_2_resolves() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("member", 2).is_some(),
            "ets:member/2 must resolve"
        );
    }

    #[test]
    fn lookup_update_counter_3_resolves() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("update_counter", 3).is_some(),
            "ets:update_counter/3 must resolve"
        );
    }

    #[test]
    fn lookup_lookup_element_3_resolves() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("lookup_element", 3).is_some(),
            "ets:lookup_element/3 must resolve"
        );
    }

    #[test]
    fn lookup_lookup_element_4_resolves() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("lookup_element", 4).is_some(),
            "ets:lookup_element/4 must resolve"
        );
    }

    #[test]
    fn lookup_paginated_match_and_select_replace_resolve() {
        // The paginated match family + select_replace must all resolve.
        let table = EtsBifTable::new();
        assert!(
            table.lookup("match", 3).is_some(),
            "ets:match/3 must resolve"
        );
        assert!(
            table.lookup("match", 1).is_some(),
            "ets:match/1 must resolve"
        );
        assert!(
            table.lookup("match_object", 3).is_some(),
            "ets:match_object/3 must resolve"
        );
        assert!(
            table.lookup("match_object", 1).is_some(),
            "ets:match_object/1 must resolve"
        );
        assert!(
            table.lookup("select_replace", 2).is_some(),
            "ets:select_replace/2 must resolve"
        );
    }

    #[test]
    fn lookup_nonexistent_returns_none() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("does_not_exist", 99).is_none(),
            "lookup for an unregistered function must return None"
        );
    }

    #[test]
    fn lookup_whereis_1_resolves() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("whereis", 1).is_some(),
            "ets:whereis/1 must resolve"
        );
    }

    #[test]
    fn all_entries_resolve_by_fa() {
        // Every entry in the static registry must be findable by its own (function, arity).
        let table = EtsBifTable::new();
        for (i, entry) in ETS_BIF_REGISTRY.iter().enumerate() {
            let idx = table.lookup(entry.function, entry.arity);
            assert!(
                idx.is_some(),
                "ets:{}/{} (registry[{i}]) must resolve in EtsBifTable",
                entry.function,
                entry.arity,
            );
        }
    }

    // -----------------------------------------------------------------------
    // ets:whereis/1 behaviour (OTP `erl_db.c::ets_whereis_1`)
    // -----------------------------------------------------------------------

    fn caller_pid() -> ErlPid {
        ErlPid::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            1,
            0,
            0,
        )
    }

    fn atom_arg(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
    }

    fn make_ets() -> RwLock<EtsRegistry> {
        RwLock::new(EtsRegistry::new())
    }

    #[test]
    fn whereis_returns_undefined_for_unknown_name() {
        let ets = make_ets();
        let res = shim_whereis_1(&caller_pid(), &[atom_arg("no_such_table")], &ets).unwrap();
        match res.into_repr() {
            Repr::Atom(idx) => assert_eq!(idx.atom().as_str(), "undefined"),
            other => panic!("expected `undefined` atom, got {other:?}"),
        }
    }

    #[test]
    fn whereis_resolves_named_table_to_tid() {
        // `ets:whereis/1` maps a name -> tid (that's the BIF's job).
        // Iter 32 changed `ets:new(Name, [named_table, ...])`'s *own* return
        // shape from the tid to the atom `Name` (OTP-faithful); the
        // `new_table` internal API used here still returns the tid, so the
        // whereis(name) -> tid mapping under test is unaffected. Renamed
        // from `whereis_returns_tid_for_named_table` -- the prior name read
        // as if it pinned `ets:new`'s return shape too, which it does not.
        let ets = make_ets();
        let opts = crate::TableOptions {
            named_table: true,
            ..Default::default()
        };
        let created = ets
            .write()
            .unwrap()
            .new_table(atom_arg("logger_cfg"), opts, caller_pid())
            .expect("create named table");
        let res = shim_whereis_1(&caller_pid(), &[atom_arg("logger_cfg")], &ets).unwrap();
        assert_eq!(
            TableId::from_term(&res),
            Some(created),
            "whereis must return the tid for a named table",
        );
    }

    #[test]
    fn whereis_raises_badarg_for_non_atom() {
        let ets = make_ets();
        let err = shim_whereis_1(&caller_pid(), &[Term(Repr::Int(42))], &ets).expect_err("badarg");
        assert!(
            format!("{err:?}").contains("badarg"),
            "non-atom whereis arg must raise badarg (got {err:?})",
        );
    }

    // -----------------------------------------------------------------------
    // ets:info/2 -- NoSuchTable returns `undefined` (B2 BEAM-compat fix)
    // -----------------------------------------------------------------------
    //
    // OTP `erl_db.c::ets_info_2`: when the table is not found,
    // `erts_db_find_table` returns NULL and the BIF returns `am_undefined`.
    // DREAM was incorrectly mapping `EtsError::NoSuchTable` to `badarg`.
    //
    // `observer_cli_lib:render_menu/2` uses:
    //   case ets:info(schema, owner) of
    //       undefined -> "";
    //       _ -> "Mnesia(M)"
    //   end
    // This requires `undefined`, not `badarg`, for a missing table.

    #[test]
    fn info_2_no_such_table_returns_undefined_not_badarg() {
        // B2: ets:info(NonexistentTable, owner) must return `undefined`,
        // not raise badarg. OTP source: erl_db.c::ets_info_2.
        let ets = make_ets();
        let res = shim_info_2(
            &caller_pid(),
            &[atom_arg("schema"), atom_arg("owner")],
            &ets,
        )
        .expect("ets:info/2 on missing table must not raise");
        match res.into_repr() {
            Repr::Atom(idx) => assert_eq!(
                idx.atom().as_str(),
                "undefined",
                "ets:info(missing, key) must return `undefined`",
            ),
            other => panic!("expected `undefined` atom, got {other:?}"),
        }
    }

    #[test]
    fn info_1_no_such_table_returns_undefined_not_badarg() {
        // B2: ets:info(NonexistentTable) must return `undefined`,
        // not raise badarg. OTP source: erl_db.c::ets_info_1.
        let ets = make_ets();
        let res = shim_info_1(&caller_pid(), &[atom_arg("schema")], &ets)
            .expect("ets:info/1 on missing table must not raise");
        match res.into_repr() {
            Repr::Atom(idx) => assert_eq!(
                idx.atom().as_str(),
                "undefined",
                "ets:info(missing) must return `undefined`",
            ),
            other => panic!("expected `undefined` atom, got {other:?}"),
        }
    }

    #[test]
    fn info_2_existing_table_returns_value() {
        // Sanity: ets:info/2 on a real table still returns the proper value.
        let ets = make_ets();
        let opts = crate::TableOptions {
            named_table: true,
            ..Default::default()
        };
        ets.write()
            .unwrap()
            .new_table(atom_arg("my_table"), opts, caller_pid())
            .expect("create table");
        let res = shim_info_2(
            &caller_pid(),
            &[atom_arg("my_table"), atom_arg("type")],
            &ets,
        )
        .expect("ets:info/2 on existing table must not raise");
        // type is 'set' (the default)
        match res.into_repr() {
            Repr::Atom(idx) => assert_eq!(idx.atom().as_str(), "set"),
            other => panic!("expected `set` atom for type info, got {other:?}"),
        }
    }

    fn list_arg(items: Vec<Term>) -> Term {
        list_from_vec(items)
    }

    fn tuple_arg(items: Vec<Term>) -> Term {
        Term(Repr::Tuple(Box::new(items)))
    }

    /// `build_opts_from_info` reconstructs every table option from a captured
    /// `ets:info/1` snapshot, not just name and type.
    #[test]
    fn build_opts_from_info_preserves_metadata() {
        let info = list_arg(vec![
            tuple_arg(vec![atom_arg("name"), atom_arg("saved")]),
            tuple_arg(vec![atom_arg("type"), atom_arg("ordered_set")]),
            tuple_arg(vec![atom_arg("protection"), atom_arg("public")]),
            tuple_arg(vec![atom_arg("named_table"), atom_arg("true")]),
            tuple_arg(vec![atom_arg("keypos"), Term(Repr::Int(2))]),
            tuple_arg(vec![atom_arg("read_concurrency"), atom_arg("true")]),
            tuple_arg(vec![atom_arg("write_concurrency"), atom_arg("true")]),
        ]);
        let (name, opts_term) = build_opts_from_info(&info);
        assert!(matches!(&name.0, Repr::Atom(a) if a.atom().as_str() == "saved"));
        let opts = parse_table_options(&opts_term).expect("rebuilt opts must parse");
        assert_eq!(opts.table_type, crate::TableType::OrderedSet);
        assert_eq!(opts.access, crate::AccessMode::Public);
        assert!(opts.named_table);
        assert_eq!(opts.keypos, 2);
        assert!(opts.read_concurrency);
        assert!(opts.write_concurrency);
    }

    /// Full `tab2file/2` -> `file2tab/1` round trip preserves type, protection,
    /// keypos, and the concurrency flags -- matching OTP's file2tab fidelity.
    /// (The saved table is unnamed so the restore does not collide with the
    /// still-live source name; named-table restore conflicts are an OTP-faithful
    /// AlreadyExists, exercised separately by the registry's named-table tests.)
    #[test]
    fn tab2file_file2tab_round_trip_preserves_options() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("dream_ets_t2f_{}.ets", std::process::id()));
        let path_str = path.to_str().unwrap().to_owned();
        let filename = list_arg(
            path_str
                .bytes()
                .map(|b| Term(Repr::Int(b as i64)))
                .collect(),
        );

        let ets = make_ets();
        // Unnamed source table with a distinctive option set.
        let opts_term = list_arg(vec![
            atom_arg("ordered_set"),
            atom_arg("public"),
            tuple_arg(vec![atom_arg("keypos"), Term(Repr::Int(2))]),
            tuple_arg(vec![atom_arg("read_concurrency"), atom_arg("true")]),
            tuple_arg(vec![atom_arg("write_concurrency"), atom_arg("true")]),
        ]);
        let opts = parse_table_options(&opts_term).unwrap();
        let id = ets
            .write()
            .unwrap()
            .new_table(atom_arg("src"), opts, caller_pid())
            .unwrap();
        let tid = id.to_term();
        ets.read()
            .unwrap()
            .insert(
                &tid,
                &caller_pid(),
                tuple_arg(vec![atom_arg("a"), Term(Repr::Int(1))]),
            )
            .unwrap();

        shim_tab2file_2(&caller_pid(), &[tid.clone(), filename.clone()], &ets)
            .expect("tab2file must succeed");
        let restored =
            shim_file2tab_1(&caller_pid(), &[filename], &ets).expect("file2tab must succeed");
        let new_tid = match &restored.0 {
            Repr::Tuple(t) if t.len() == 2 => t[1].clone(),
            other => panic!("file2tab must return {{ok, Tid}}, got {other:?}"),
        };

        let info_of = |key: &str| -> Term {
            shim_info_2(&caller_pid(), &[new_tid.clone(), atom_arg(key)], &ets).unwrap()
        };
        let is_atom = |t: &Term, s: &str| matches!(&t.0, Repr::Atom(a) if a.atom().as_str() == s);

        assert!(is_atom(&info_of("type"), "ordered_set"));
        assert!(is_atom(&info_of("protection"), "public"));
        assert!(is_atom(&info_of("read_concurrency"), "true"));
        assert!(is_atom(&info_of("write_concurrency"), "true"));
        let keypos = info_of("keypos");
        assert!(matches!(&keypos.0, Repr::Int(2)), "keypos must round-trip");

        let _ = std::fs::remove_file(&path);
    }
}
