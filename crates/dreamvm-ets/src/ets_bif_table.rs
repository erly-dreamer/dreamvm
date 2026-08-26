//! ETS BIF dispatch table.
//!
//! [`EtsBifTable`] wires the `ets:*` BIF surface into the interpreter dispatch
//! loop. The dispatch function type carries a `&mut EtsRegistry` so each BIF
//! can mutate ETS state at call time, rather than encoding registry access
//! through global state; this mirrors how process BIFs carry their context.
//!
//! [`ETS_BIF_REGISTRY`] and [`ETS_HO_BIF_REGISTRY`] are the exact static
//! inventories of `ets:*/N` functions. The compatibility matrix checks them
//! against the declared OTP surface, so this rustdoc does not keep a parallel
//! hand-maintained list.

use std::collections::HashMap;
use std::sync::RwLock;

use dreamvm_error::Exception;
use dreamvm_term::{Pid as DreamPid, ReprView, Term};

use crate::match_spec::{compile_match_spec, term_to_list};
use crate::registry::{EtsRegistry, TableId, parse_table_options};
use crate::table::{WriteConcurrency, atom_term, effective_write_concurrency};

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
    let table_name = match table_arg.view() {
        ReprView::Atom(idx) => idx.atom().as_str().to_string(),
        ReprView::Int(n) => format!("tid:{n}"),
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

fn insert_trace_key(object: &Term) -> &Term {
    match object.view() {
        ReprView::Tuple(elems) if !elems.is_empty() => &elems[0],
        _ => object,
    }
}

fn trace_ets_pg_insert(table_arg: &Term, object: &Term) {
    if !tracing::enabled!(target: "dreamvm_ets::pg_shim", tracing::Level::TRACE) {
        return;
    }
    trace_ets_pg("insert", table_arg, insert_trace_key(object), None);
}

// ---------------------------------------------------------------------------
// EtsBifFn
// ---------------------------------------------------------------------------

/// Function pointer type for ETS BIFs.
///
/// Carries the calling process's `DreamPid`, the argument slice, and a
/// reference to the `RwLock`-wrapped VM `EtsRegistry`.
///
/// Each BIF acquires the appropriate lock internally:
/// - Data BIFs (insert, lookup, delete by key, select, and similar operations)
///   take `ets.read()`. The resolved `Arc<Table>` provides interior metadata
///   and storage locks.
/// - Directory-mutating BIFs (`new/2`, `delete/1`, and `rename/2`) take
///   `ets.write()`;
///   these modify `tables`, `named`, or `next_id` and need exclusive access
///   to the directory.
pub type EtsBifFn =
    fn(caller: &DreamPid, args: &[Term], ets: &RwLock<EtsRegistry>) -> Result<Term, Exception>;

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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let opts = parse_table_options(&args[1]).map_err(|e| e.into_exception())?;
    let named = opts.named_table;
    // new_table mutates the directory (tables, named, next_id): write lock.
    let mut guard = ets.write().expect("ets registry lock poisoned");
    let id = guard
        .new_table(args[0].clone(), opts, caller.clone())
        .map_err(|e| e.into_exception())?;
    // OTP `ets:new/2` (`erl_db.c::ets_new_2`): with the `named_table`
    // option the return value is the table's atom `Name` (not the Tid);
    // without it, the return is the Tid -- a reference since OTP 27+
    // (`is_reference(Tid)` is `true`, N5). Callers like
    // `code_server.erl:95` `Db = ets:whereis(ets:new(?moddb, [named_table,
    // protected]))` depend on the named form -- ets:whereis(Tid) raises badarg
    // (whereis expects an atom name).
    if named {
        Ok(args[0].clone())
    } else {
        Ok(guard
            .tid_term_for(id)
            .expect("freshly created table must carry a tid ref"))
    }
}

fn shim_insert_2(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    trace_ets_pg_insert(&args[0], &args[1]);
    // insert is &self (per-table lock only): read lock.
    ets.read()
        .expect("ets registry lock poisoned")
        .insert(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())?;
    Ok(atom_term("true"))
}

fn shim_insert_new_2(
    caller: &DreamPid,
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
    _caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    let tids = ets
        .read()
        .expect("ets registry lock poisoned")
        .all_table_terms();
    // Build a proper list from the Vec<Term>.
    let mut acc = Term::nil();
    for t in tids.into_iter().rev() {
        acc = Term::cons(t, acc);
    }
    Ok(acc)
}

/// Snapshot the node-local table directory for the process-aware
/// `internal_request_all/0` completion in the interpreter. The ordinary ETS
/// dispatch seam has no process mailbox or reference authority, so this shim
/// returns the payload; the interpreter mints the request ref and installs the
/// scheduler-count replies before exposing that ref to BEAM code.
fn shim_internal_request_all_0(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    shim_all_0(caller, args, ets)
}

fn shim_lookup_2(
    caller: &DreamPid,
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
        let table_name = match args[0].view() {
            ReprView::Atom(idx) => idx.atom().as_str().to_string(),
            _ => String::new(),
        };
        if table_name.contains("PubSub")
            || table_name.contains("pg")
            || table_name.starts_with("Elixir.")
        {
            let is_empty = matches!(result.view(), ReprView::Nil);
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
    caller: &DreamPid,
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
    _caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    // OTP `ets_whereis_1` (`erl_db.c::ets_whereis_1`): non-atom arg ->
    // badarg; atom with no named table -> `undefined`; atom with a named
    // table -> the tid reference (N5; usable for every `ets:*` op).
    let name = match args[0].view() {
        ReprView::Atom(idx) => idx.atom().as_str(),
        _ => return Err(crate::EtsError::BadArg.into_exception()),
    };
    let guard = ets.read().expect("ets registry lock poisoned");
    match guard.get_by_name(name) {
        Some(arc) => {
            let id = TableId(arc.id);
            Ok(guard
                .tid_term_for(id)
                .expect("named table must carry a tid ref"))
        }
        None => Ok(atom_term("undefined")),
    }
}

fn shim_delete_2(
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.read()
        .expect("ets registry lock poisoned")
        .delete_all_objects(&args[0], caller)
        .map_err(|e| e.into_exception())
}

fn shim_internal_delete_all_2(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .internal_delete_all(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_info_1(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    // OTP `erl_db.c::ets_info_1`: when the table does not exist, return the
    // atom `undefined` (not badarg). All other errors surface as badarg.
    // OTP source: `erts_db_find_table` returns NULL -> BIF returns `am_undefined`.
    let registry = ets.read().expect("ets registry lock poisoned");
    if !matches!(args[0].view(), ReprView::Atom(_)) && !registry.is_ets_tid(&args[0]) {
        return Err(crate::EtsError::BadArg.into_exception());
    }
    match registry.info_all(&args[0], caller) {
        Ok(v) => Ok(v),
        Err(crate::EtsError::NoSuchTable) => Ok(atom_term("undefined")),
        Err(e) => Err(e.into_exception()),
    }
}

fn shim_info_2(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let key_str = match args[1].view() {
        ReprView::Atom(idx) => idx.atom().as_str(),
        _ => return Err(crate::EtsError::BadArg.into_exception()),
    };
    // OTP `erl_db.c::ets_info_2`: when the table does not exist, return the
    // atom `undefined` (not badarg). All other errors surface as badarg.
    // OTP source: `erts_db_find_table` returns NULL -> BIF returns `am_undefined`.
    // Verified: `observer_cli_lib:render_menu/2` pattern-matches `undefined`
    // from `ets:info(schema, owner)` when mnesia is not running.
    let registry = ets.read().expect("ets registry lock poisoned");
    if !matches!(args[0].view(), ReprView::Atom(_)) && !registry.is_ets_tid(&args[0]) {
        return Err(crate::EtsError::BadArg.into_exception());
    }
    match registry.info_item(&args[0], caller, key_str) {
        Ok(v) => Ok(v),
        Err(crate::EtsError::NoSuchTable) => Ok(atom_term("undefined")),
        Err(e) => Err(e.into_exception()),
    }
}

fn shim_select_2(
    caller: &DreamPid,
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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.read()
        .expect("ets registry lock poisoned")
        .select3(&args[0], caller, &args[1], &args[2])
        .map_err(|e| e.into_exception())
}

fn shim_select_1(
    _caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.read()
        .expect("ets registry lock poisoned")
        .select_reverse3(&args[0], caller, &args[1], &args[2])
        .map_err(|e| e.into_exception())
}

fn shim_select_reverse_1(
    _caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.read()
        .expect("ets registry lock poisoned")
        .select_delete(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_internal_select_delete_2(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    shim_select_delete_2(caller, args, ets)
}

fn shim_match_delete_2(
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.read()
        .expect("ets registry lock poisoned")
        .match3(&args[0], caller, &args[1], &args[2])
        .map_err(|e| e.into_exception())
}

fn shim_match_1(
    _caller: &DreamPid,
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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.read()
        .expect("ets registry lock poisoned")
        .match_object3(&args[0], caller, &args[1], &args[2])
        .map_err(|e| e.into_exception())
}

fn shim_match_object_1(
    _caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let pos = match args[2].view() {
        ReprView::Int(n) if n >= 1 => n as usize,
        _ => return Err(crate::EtsError::BadArg.into_exception()),
    };
    trace_ets_pg("lookup_element", &args[0], &args[1], None);
    let result = ets
        .read()
        .expect("ets registry lock poisoned")
        .lookup_element(&args[0], caller, args[1].clone(), pos)
        .map_err(|e| e.into_exception());
    if tracing::enabled!(target: "dreamvm_ets::pg_shim", tracing::Level::TRACE) {
        let table_name = match args[0].view() {
            ReprView::Atom(idx) => idx.atom().as_str().to_string(),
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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    let pos = match args[2].view() {
        ReprView::Int(n) if n >= 1 => n as usize,
        _ => return Err(crate::EtsError::BadArg.into_exception()),
    };
    trace_ets_pg("lookup_element_default", &args[0], &args[1], None);
    let result = ets
        .read()
        .expect("ets registry lock poisoned")
        .lookup_element_default(&args[0], caller, args[1].clone(), pos, args[3].clone())
        .map_err(|e| e.into_exception());
    if tracing::enabled!(target: "dreamvm_ets::pg_shim", tracing::Level::TRACE) {
        let table_name = match args[0].view() {
            ReprView::Atom(idx) => idx.atom().as_str().to_string(),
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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let registry = ets.read().expect("ets registry lock poisoned");
    let new_owner = match args[1].view() {
        ReprView::Pid(p) if p.local_parts(registry.identity_domain()).is_some() => p.clone(),
        _ => return Err(crate::EtsError::BadArg.into_exception()),
    };
    // give_away is &self (only mutates per-table owner field): read lock.
    registry
        .give_away(&args[0], caller, new_owner, args[2].clone())
        .map_err(|e| e.into_exception())
}

fn shim_update_element_3(
    caller: &DreamPid,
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
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.read()
        .expect("ets registry lock poisoned")
        .update_counter(&args[0], caller, args[1].clone(), &args[2], None)
        .map_err(|e| e.into_exception())
}

fn shim_update_element_4(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    ets.read()
        .expect("ets registry lock poisoned")
        .update_element_default(&args[0], caller, args[1].clone(), &args[2], args[3].clone())
        .map_err(|e| e.into_exception())
}

fn shim_update_counter_4(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    ets.read()
        .expect("ets registry lock poisoned")
        .update_counter(
            &args[0],
            caller,
            args[1].clone(),
            &args[2],
            Some(args[3].clone()),
        )
        .map_err(|e| e.into_exception())
}

fn shim_select_count_2(
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    caller: &DreamPid,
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
    _caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    // match_spec_compile mints + stores a reference handle: write lock.
    ets.write()
        .expect("ets registry lock poisoned")
        .match_spec_compile(&args[0])
        .map_err(|e| e.into_exception())
}

fn shim_is_compiled_ms_1(
    _caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    let is_ms = ets
        .read()
        .expect("ets registry lock poisoned")
        .is_compiled_ms(&args[0]);
    Ok(atom_term(if is_ms { "true" } else { "false" }))
}

fn shim_match_spec_run_r_3(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.read()
        .expect("ets registry lock poisoned")
        .match_spec_run_r(&args[0], caller, &args[1], &args[2])
        .map_err(|e| e.into_exception())
}

fn shim_repair_continuation_2(
    _caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    if matches!(args[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "$end_of_table") {
        return Ok(args[0].clone());
    }
    if !repair_continuation_wrapper_shape(&args[0]) {
        return Err(
            Exception::function_clause_no_interner().with_synthetic_top_frame(
                atom_term("ets"),
                atom_term("repair_continuation"),
                list_from_vec(args.to_vec()),
            ),
        );
    }

    let registry = ets.read().expect("ets registry lock poisoned");
    if !registry.is_compiled_ms(&args[1])
        && let Err(error) = compile_match_spec(&args[1])
    {
        return Err(crate::EtsError::from(error)
            .into_exception()
            .with_synthetic_top_frame(
                atom_term("ets"),
                atom_term("match_spec_compile"),
                list_from_vec(vec![args[1].clone()]),
            ));
    }
    registry
        .repair_continuation(&args[0], &args[1])
        .map_err(|e| e.into_exception())
}

/// Whether `cont` reaches an OTP `repair_continuation/2` wrapper body.
///
/// OTP accepts its two guarded 6/8-tuples. DREAM additionally accepts its own
/// opaque 3-tuple continuation, preserving the representation produced by
/// `select/3`; every other shape fails in the Erlang wrapper before match-spec
/// compilation.
fn repair_continuation_wrapper_shape(cont: &Term) -> bool {
    let ReprView::Tuple(elements) = cont.view() else {
        return false;
    };
    match elements.len() {
        3 => {
            matches!(elements[0].view(), ReprView::Atom(atom)
                if atom.atom().as_str() == "$dream_ets_cont")
                && term_to_list(&elements[1]).is_some()
                && matches!(elements[2].view(), ReprView::Int(limit) if limit > 0)
        }
        6 => {
            matches!(elements[1].view(), ReprView::Int(_) | ReprView::BigInt(_))
                && matches!(elements[2].view(), ReprView::Int(_) | ReprView::BigInt(_))
                && term_to_list(&elements[4]).is_some()
                && matches!(elements[5].view(), ReprView::Int(_) | ReprView::BigInt(_))
        }
        8 => {
            matches!(elements[3].view(), ReprView::Int(_) | ReprView::BigInt(_))
                && term_to_list(&elements[5]).is_some()
                && matches!(elements[6].view(), ReprView::Int(_) | ReprView::BigInt(_))
                && matches!(elements[7].view(), ReprView::Int(_) | ReprView::BigInt(_))
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// ets:tab2file/2,3 -- disk_log halt-log writer
// ---------------------------------------------------------------------------
//
// Writes the OTP `ets:tab2file/2,3` on-disk format via the erly-owned
// `erly-ets-snapshot` writer (which frames items through `erly-disk-log`).
// The bytes are byte-faithful to C BEAM's `ets:tab2file` output: a disk_log
// halt-log whose first item is the header tuple
// `list_to_tuple(ets:info(Tab) ++ [{major_version,1},{minor_version,0},
// {extended_info,...}])`, one item per stored object, and -- when
// `extended_info /= []` -- the trailer `['$end_of_table', [{count,N},
// {md5,Digest}]]`.
//
// This is the exact inverse of `shim_file2tab_1` below: a table written here
// reads back through `erly_ets_snapshot::open` with identical objects and
// metadata, and a file written by C BEAM reads back identically through both.
// The DREAM-native ETF format (magic 0x44455453) it replaced was readable
// only by DREAM -- a format asymmetry that this rewrite removes.
//
// `tab2file/2` writes with `extended_info=[]` (no trailer), matching OTP's
// default. `tab2file/3` honours `{extended_info, [object_count | md5sum]}`
// and the `sync` option (DREAM's `std::fs::write` is already durable per
// whole-file replace, so `sync` is a no-op satisfied by construction).
//
// OTP source: `lib/stdlib/src/ets.erl` `tab2file/2,3` (pure Erlang, disk_log),
// item order + md5 semantics at `ets.erl:2900-2962` (OTP 29).

fn flatten_charlist_or_binary(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Binary(b) => std::str::from_utf8(b).ok().map(str::to_owned),
        ReprView::Nil | ReprView::Cons(_, _) => {
            // Charlist: collect integer chars.
            let mut chars = Vec::new();
            let mut cur = t;
            loop {
                match cur.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(cell_h, cell_t) => {
                        let (h, tail) = (cell_h, cell_t);
                        match h.view() {
                            ReprView::Int(n) if (0..=127).contains(&n) => chars.push(n as u8),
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

/// `ets:tab2file/2` -- dump a table to disk in the OTP halt-log format with no
/// extended info (no trailer), matching OTP's `tab2file/2` default.
fn shim_tab2file_2(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    tab2file_write(caller, &args[0], &args[1], None, ets)
}

/// `ets:tab2file/3` -- dump a table to disk, honouring `{extended_info, [...]}`.
///
/// Supported options: `{extended_info, [object_count | md5sum]}` (emits the
/// `['$end_of_table', [{count,N}] ++ [{md5,Digest}]]` trailer) and
/// `{sync, boolean()}` (a durability no-op for the whole-file write). Unknown and malformed
/// option-list entries return ordinary `{error, Reason}` tuples, matching
/// `ets.erl::parse_ft_options/1`.
///
/// OTP source: `lib/stdlib/src/ets.erl` `tab2file/3` + `parse_ft_options/1`.
fn shim_tab2file_3(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    tab2file_write(caller, &args[0], &args[1], Some(&args[2]), ets)
}

/// Shared writer for `tab2file/2,3`: collect the table metadata + objects,
/// build the `erly_ets_snapshot` header, convert objects to `erly_etf::Term`,
/// and write the halt-log file. The exact inverse of [`shim_file2tab_1`].
fn tab2file_write(
    caller: &DreamPid,
    tab: &Term,
    file: &Term,
    options: Option<&Term>,
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    use erly_ets_snapshot::{EtsHeader, EtsKind, EtsProtection};

    // Collect metadata + objects under a single read lock (matches OTP taking
    // ets:info before parsing options or touching the destination file).
    // At this public wrapper boundary, only an atom or an ETS tid is a valid
    // table identifier. A missing name or stale ETS tid returns `{error,
    // badtab}`; structurally invalid terms and ordinary references raise
    // `badarg`, exactly like OTP's ets.erl wrapper around ets:info/1.
    let (meta, objects) = {
        let registry = ets.read().expect("ets registry lock poisoned");
        let structurally_valid =
            matches!(tab.view(), ReprView::Atom(_)) || registry.is_ets_tid(tab);
        if !structurally_valid {
            return Err(crate::EtsError::BadArg.into_exception());
        }
        match registry.tab2file_meta(tab, caller) {
            Ok(snapshot) => snapshot,
            Err(crate::EtsError::NoSuchTable | crate::EtsError::AccessDenied) => {
                return Ok(tab2file_error(atom_term("badtab")));
            }
            Err(error) => return Err(error.into_exception()),
        }
    };

    let extended_info = match options {
        None => Vec::new(),
        Some(options) => match parse_tab2file_options(options) {
            Ok(extended) => extended,
            Err(Tab2FileOptionsError::NotList) => {
                return Err(Exception::function_clause_no_interner());
            }
            Err(error) => return Ok(error.into_result()),
        },
    };

    let filename =
        flatten_charlist_or_binary(file).ok_or_else(|| crate::EtsError::BadArg.into_exception())?;

    // Header name: the table's creation-name atom, carried for EVERY table
    // (named or not), matching `ets:info(T, name)` and OTP's tab2file header
    // (the dump header is the `ets:info(Tab)` proplist, whose `name` is the
    // creation-name even for an unnamed table). `file2tab` restores it as the
    // creation-name of an unnamed table when `named_table` is absent. Verified
    // live against OTP 29.0.5.
    let name_atom = match meta.name.as_ref().map(dreamvm_term::Term::view) {
        Some(ReprView::Atom(idx)) => idx.atom().clone(),
        _ => undefined_atom(),
    };

    let kind = match meta.table_type {
        crate::table::TableType::Set => EtsKind::Set,
        crate::table::TableType::Bag => EtsKind::Bag,
        crate::table::TableType::DuplicateBag => EtsKind::DuplicateBag,
        crate::table::TableType::OrderedSet => EtsKind::OrderedSet,
    };
    let protection = match meta.access {
        crate::table::AccessMode::Public => EtsProtection::Public,
        crate::table::AccessMode::Protected => EtsProtection::Protected,
        crate::table::AccessMode::Private => EtsProtection::Private,
    };

    // The concurrency flags live in the header `extras` so `file2tab` restores
    // them (shim_file2tab_1 reads read_concurrency / write_concurrency /
    // decentralized_counters from extras). OTP carries these in the full
    // ets:info proplist and file2tab re-applies each value verbatim
    // (`ets.erl::create_tab`, `{write_concurrency, _}=Wcc -> [Wcc | ...]`), so
    // we emit the status-flag derived `ets:info/2` value, not the raw request.
    let bool_atom = |b: bool| -> erly_etf::Term {
        erly_etf::Term::Atom(intern_atom(if b { "true" } else { "false" }))
    };
    let wc_extra = write_concurrency_to_etf(effective_write_concurrency(
        meta.table_type,
        meta.access,
        meta.write_concurrency,
    ));
    let extras = vec![
        (
            intern_atom("read_concurrency"),
            bool_atom(meta.read_concurrency),
        ),
        (intern_atom("write_concurrency"), wc_extra),
        (
            intern_atom("decentralized_counters"),
            bool_atom(meta.decentralized_counters),
        ),
    ];

    let header = EtsHeader {
        name: name_atom,
        kind,
        protection,
        named_table: meta.named_table,
        keypos: meta.keypos as u32,
        size: meta.size,
        // STDLIB file-format version since 1.5.1 (ets.erl ?MAJOR_F2T_VERSION /
        // ?MINOR_F2T_VERSION). The writer emits these unconditionally.
        major_version: 1,
        minor_version: 0,
        extended_info,
        extras,
    };

    // Convert each dream object to erly_etf::Term (same forward path as
    // erlang:term_to_binary/1). A non-encodable object is a malformed table
    // value; surface it as badarg rather than writing a truncated file.
    let mut etf_objects: Vec<erly_etf::Term> = Vec::with_capacity(objects.len());
    for obj in &objects {
        let etf =
            dreamvm_etf::dream_to_etf(obj).map_err(|_| crate::EtsError::BadArg.into_exception())?;
        etf_objects.push(etf);
    }

    // Encode the snapshot, then write whole-file. Encoding never fails (pure);
    // the io::Error from the write maps to {error, Reason} per OTP's contract.
    let bytes = erly_ets_snapshot::encode_snapshot(&header, etf_objects);
    std::fs::write(&filename, &bytes).map_err(io_error_to_exception)?;

    Ok(atom_term("ok"))
}

/// Parse `tab2file/3`'s option list into the requested `extended_info` flags.
///
/// Accepts one `{extended_info, [object_count | md5sum]}` entry plus any number
/// of `{sync, true | false}` entries. Unknown entries and improper list tails
/// retain OTP's distinct `unknown_option` / `malformed_option` reasons.
fn parse_tab2file_options(
    opts: &Term,
) -> Result<Vec<erly_ets_snapshot::EtsExtendedInfo>, Tab2FileOptionsError> {
    if !matches!(opts.view(), ReprView::Nil | ReprView::Cons(_, _)) {
        return Err(Tab2FileOptionsError::NotList);
    }
    let mut extended = Vec::new();
    let mut cur = opts.clone();
    let mut saw_extended_info = false;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, t) => {
                parse_one_tab2file_option(h, &mut extended, &mut saw_extended_info)?;
                cur = t.clone();
            }
            _ => return Err(Tab2FileOptionsError::Malformed(cur)),
        }
    }
    Ok(extended)
}

/// Parse a single `tab2file/3` option into `extended`.
fn parse_one_tab2file_option(
    opt: &Term,
    extended: &mut Vec<erly_ets_snapshot::EtsExtendedInfo>,
    saw_extended_info: &mut bool,
) -> Result<(), Tab2FileOptionsError> {
    use erly_ets_snapshot::EtsExtendedInfo;

    match opt.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let key = match elems[0].view() {
                ReprView::Atom(idx) => idx.atom().as_str().to_string(),
                _ => return Err(Tab2FileOptionsError::Unknown(opt.clone())),
            };
            match key.as_str() {
                "sync"
                    if matches!(elems[1].view(), ReprView::Atom(a)
                        if matches!(a.atom().as_str(), "true" | "false")) =>
                {
                    Ok(())
                }
                "extended_info" if !*saw_extended_info => {
                    *saw_extended_info = true;
                    let mut list = elems[1].clone();
                    loop {
                        match list.view() {
                            ReprView::Nil => return Ok(()),
                            ReprView::Cons(h, t) => {
                                match h.view() {
                                    ReprView::Atom(a) if a.atom().as_str() == "object_count" => {
                                        extended.push(EtsExtendedInfo::ObjectCount);
                                    }
                                    ReprView::Atom(a) if a.atom().as_str() == "md5sum" => {
                                        extended.push(EtsExtendedInfo::Md5Sum);
                                    }
                                    _ => {
                                        return Err(Tab2FileOptionsError::Unknown(list_from_vec(
                                            vec![Term::tuple(vec![
                                                atom_term("extended_info"),
                                                list_from_vec(vec![h.clone()]),
                                            ])],
                                        )));
                                    }
                                }
                                list = t.clone();
                            }
                            _ => return Err(Tab2FileOptionsError::Malformed(list)),
                        }
                    }
                }
                _ => Err(Tab2FileOptionsError::Unknown(opt.clone())),
            }
        }
        _ => Err(Tab2FileOptionsError::Unknown(opt.clone())),
    }
}

#[derive(Debug)]
enum Tab2FileOptionsError {
    Unknown(Term),
    Malformed(Term),
    NotList,
}

impl Tab2FileOptionsError {
    fn into_result(self) -> Term {
        match self {
            Self::Unknown(option) => {
                tab2file_error(Term::tuple(vec![atom_term("unknown_option"), option]))
            }
            Self::Malformed(tail) => {
                tab2file_error(Term::tuple(vec![atom_term("malformed_option"), tail]))
            }
            Self::NotList => unreachable!("non-list options raise function_clause"),
        }
    }
}

fn tab2file_error(reason: Term) -> Term {
    Term::tuple(vec![atom_term("error"), reason])
}

/// Map an `io::Error` from the file write to OTP's `{error, Reason}` shape.
fn io_error_to_exception(e: std::io::Error) -> Exception {
    let reason = erly_symbols::Atom::from_utf8(e.to_string().as_bytes())
        .unwrap_or_else(|_| erly_symbols::Atom::from_utf8(b"file_error").unwrap());
    Exception::error(Term::tuple(vec![atom_term("error"), Term::atom(reason)]))
}

/// Intern an ASCII header atom for the erly snapshot writer.
fn intern_atom(name: &str) -> erly_symbols::Atom {
    erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static ASCII header atom")
}

/// Encode a `write_concurrency` value as the ETF header term OTP's tab2file
/// writes (the `ets:info/2` value): an atom for `false`/`true`/`auto`, or the
/// `{debug_hash_fixed_number_of_locks, N}` tuple. The lock count is emitted in
/// its canonical small/large integer form.
fn write_concurrency_to_etf(wc: WriteConcurrency) -> erly_etf::Term {
    match wc {
        WriteConcurrency::Off => erly_etf::Term::Atom(intern_atom("false")),
        WriteConcurrency::On => erly_etf::Term::Atom(intern_atom("true")),
        WriteConcurrency::Auto => erly_etf::Term::Atom(intern_atom("auto")),
        WriteConcurrency::ExplicitLocks(n) => erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(intern_atom("debug_hash_fixed_number_of_locks")),
            etf_small_int(n),
        ]),
    }
}

/// Encode a small non-negative integer as the ETF integer variant OTP would emit
/// for it (`SMALL_INTEGER_EXT` for `0..=255`, else `INTEGER_EXT`).
fn etf_small_int(n: u32) -> erly_etf::Term {
    if n <= u8::MAX as u32 {
        erly_etf::Term::SmallInteger(n as u8)
    } else {
        erly_etf::Term::Integer(n as i32)
    }
}

/// Read the integer value from an ETF small/regular integer header term, if it
/// is one. Used to restore the `debug_hash_fixed_number_of_locks` lock count on
/// `file2tab`.
fn etf_int_value(t: &erly_etf::Term) -> Option<i64> {
    match t {
        erly_etf::Term::SmallInteger(n) => Some(*n as i64),
        erly_etf::Term::Integer(n) => Some(*n as i64),
        _ => None,
    }
}

/// The `undefined` atom used for an unnamed table's header name.
fn undefined_atom() -> erly_symbols::Atom {
    intern_atom("undefined")
}

// ---------------------------------------------------------------------------
// ets:file2tab/1 -- disk_log halt-log reader
// ---------------------------------------------------------------------------
//
// Reads a file written by OTP's `ets:tab2file/2,3` (disk_log halt-log format)
// via `erly_ets_snapshot::open`. Creates a new ETS table from the header
// metadata and inserts all stored objects. Returns `{ok, Table}` or raises
// `{error, Reason}`.
//
// The header carries: table name, type (set/bag/duplicate_bag/ordered_set),
// protection, named_table flag, keypos, and optionally the concurrency flags
// in the `extras` list. Each object is an `erly_etf::Term` that is converted
// to a `dreamvm_term::Term` via `dreamvm_etf::etf_to_dream_unindexed` before
// insertion (same path as `binary_to_term`).
//
// OTP source: `lib/stdlib/src/ets.erl` `file2tab/1,2` (pure Erlang, disk_log).
// Format details: `docs/crates/dreamvm-ets.md` *tab2file/file2tab on-disk format*
// and `erly-disk-log` / `erly-ets-snapshot` source.

fn shim_file2tab_1(
    caller: &DreamPid,
    args: &[Term],
    ets: &RwLock<EtsRegistry>,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);

    let filename = flatten_charlist_or_binary(&args[0])
        .ok_or_else(|| crate::EtsError::BadArg.into_exception())?;

    // Parse the OTP disk_log halt-log snapshot via erly-ets-snapshot.
    // `open` uses std::fs synchronously (same posture as prim_file:read_file).
    let snapshot = erly_ets_snapshot::open(&filename).map_err(|e| {
        // Map parse errors to {error, Reason} per OTP ets:file2tab/1 contract.
        // OTP raises {error, {read_error, ...}} for I/O failures and
        // {error, badfile} / {error, {unsupported_file_version,...}} for format
        // problems. We match the shape exactly.
        use erly_ets_snapshot::EtsSnapshotError;
        let reason = match e {
            EtsSnapshotError::Io { .. } => {
                // OTP: {error, {read_error, {file_error, Path, Reason}}}
                // Approximate as {error, enoent} for I/O failures.
                atom_term("enoent")
            }
            EtsSnapshotError::UnsupportedVersion { major, minor } => {
                // OTP: {error, {unsupported_file_version, {Major, Minor}}}
                Term::tuple(vec![
                    atom_term("unsupported_file_version"),
                    Term::tuple(vec![Term::int(major as i64), Term::int(minor as i64)]),
                ])
            }
            _ => {
                // Format errors: {error, badfile}
                atom_term("badfile")
            }
        };
        let err = Term::tuple(vec![atom_term("error"), reason]);
        Exception::error(err)
    })?;

    let header = snapshot.header();

    // Build the table name term from the header atom.
    let name_term = Term::atom(header.name.clone());

    // Build the options list from the header fields.
    // OTP's file2tab restores: type, protection, named_table, keypos, and the
    // concurrency flags when present in the header extras.
    let type_atom = match header.kind {
        erly_ets_snapshot::EtsKind::Set => atom_term("set"),
        erly_ets_snapshot::EtsKind::Bag => atom_term("bag"),
        erly_ets_snapshot::EtsKind::DuplicateBag => atom_term("duplicate_bag"),
        erly_ets_snapshot::EtsKind::OrderedSet => atom_term("ordered_set"),
    };
    let protection_atom = match header.protection {
        erly_ets_snapshot::EtsProtection::Public => atom_term("public"),
        erly_ets_snapshot::EtsProtection::Protected => atom_term("protected"),
        erly_ets_snapshot::EtsProtection::Private => atom_term("private"),
    };
    let mut opts: Vec<Term> = vec![type_atom, protection_atom];
    if header.named_table {
        opts.push(atom_term("named_table"));
    }
    if header.keypos != 1 {
        opts.push(Term::tuple(vec![
            atom_term("keypos"),
            Term::int(header.keypos as i64),
        ]));
    }
    // Restore concurrency options from extras when present. OTP writes them to
    // the header proplist via `ets:info(Tab)` and file2tab re-applies each value
    // verbatim (`ets.erl::create_tab`). `read_concurrency` /
    // `decentralized_counters` are booleans; `write_concurrency` is the tri-state
    // `false | true | auto | {debug_hash_fixed_number_of_locks, N}`, re-applied
    // as-is so parse_table_options reproduces the original table.
    for (key, val) in &header.extras {
        let is_true = matches!(val, erly_etf::Term::Atom(a) if a.as_str() == "true");
        match key.as_str() {
            "read_concurrency" if is_true => {
                opts.push(Term::tuple(vec![
                    atom_term("read_concurrency"),
                    atom_term("true"),
                ]));
            }
            "decentralized_counters" if is_true => {
                opts.push(Term::tuple(vec![
                    atom_term("decentralized_counters"),
                    atom_term("true"),
                ]));
            }
            "write_concurrency" => {
                // `false` is the default; re-apply only the enabling forms. An
                // atom (`true`/`auto`) or the debug tuple round-trips verbatim.
                let val_term = match val {
                    erly_etf::Term::Atom(a) if a.as_str() == "true" => atom_term("true"),
                    erly_etf::Term::Atom(a) if a.as_str() == "auto" => atom_term("auto"),
                    erly_etf::Term::Tuple(elems)
                        if elems.len() == 2
                            && matches!(&elems[0], erly_etf::Term::Atom(a)
                                if a.as_str() == "debug_hash_fixed_number_of_locks") =>
                    {
                        match etf_int_value(&elems[1]) {
                            Some(n) => Term::tuple(vec![
                                atom_term("debug_hash_fixed_number_of_locks"),
                                Term::int(n),
                            ]),
                            None => continue,
                        }
                    }
                    _ => continue,
                };
                opts.push(Term::tuple(vec![atom_term("write_concurrency"), val_term]));
            }
            _ => {}
        }
    }
    let opts_term = list_from_vec(opts);

    // Create the new table. new_table mutates the directory: write lock.
    use crate::registry::parse_table_options;
    let table_opts = parse_table_options(&opts_term).map_err(|e| e.into_exception())?;
    let table_term = {
        let mut registry = ets.write().expect("ets registry lock poisoned");
        let tid = registry
            .new_table(name_term.clone(), table_opts, caller.clone())
            .map_err(|e| e.into_exception())?;
        if header.named_table {
            name_term
        } else {
            registry
                .tid_term_for(tid)
                .expect("freshly restored table must carry a public ETS tid")
        }
    };

    // Convert and insert each object.
    // `erly_etf::Term` -> `dreamvm_term::Term` via etf_to_dream_unindexed (same
    // path as `erlang:binary_to_term/1` -- atoms are built unindexed, which is
    // identity-correct for cross-session round-trips per dreamvm-etf::conv).
    let reg = ets.read().expect("ets registry lock poisoned");
    for etf_obj in snapshot.objects() {
        let dream_obj = dreamvm_etf::etf_to_dream_unindexed(etf_obj).map_err(|_| {
            let err = Term::tuple(vec![atom_term("error"), atom_term("badfile")]);
            Exception::error(err)
        })?;
        reg.insert(&table_term, caller, dream_obj)
            .map_err(|e| e.into_exception())?;
    }
    drop(reg);

    Ok(Term::tuple(vec![atom_term("ok"), table_term]))
}

/// Build a proper Erlang list term from a `Vec<Term>`.
fn list_from_vec(items: Vec<Term>) -> Term {
    let mut acc = Term::nil();
    for item in items.into_iter().rev() {
        acc = Term::cons(item, acc);
    }
    acc
}

// ---------------------------------------------------------------------------
// ETS_BIF_REGISTRY
// ---------------------------------------------------------------------------

/// Static ETS BIF registry: 60 regular `ets:*/N` BIFs covering the OTP `ets:*`
/// surface needed for OTP-behaviour and Phoenix acceptance (the 2 higher-order
/// BIFs `foldl/3` / `foldr/3` live in `ETS_HO_BIF_REGISTRY`). Includes the
/// `select/1,3` + `select_delete/2` + `match_delete/2` family that
/// Phoenix.Tracker.State requires, the paginated `match/1,3` +
/// `match_object/1,3` continuation variants and `select_replace/2`, plus
/// `select_count/2`, `select_reverse/1,2,3`, `slot/2`, `rename/2`,
/// `take/2`, `safe_fixtable/2`, `setopts/2`, `match_spec_compile/1`,
/// `is_compiled_ms/1`,
/// `match_spec_run/2`, `repair_continuation/2`, `tab2file/2`, `file2tab/1`,
/// and the OTP-25 combined iterate+lookup family `first_lookup/1`,
/// `last_lookup/1`, `next_lookup/2`, `prev_lookup/2` plus
/// `delete_all_objects/1`) and the exported internal request/delete protocol
/// (`internal_request_all/0`, `internal_delete_all/2`, and
/// `internal_select_delete/2`).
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
        function: "internal_request_all",
        arity: 0,
        cost: 5,
        func: shim_internal_request_all_0,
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
        function: "internal_delete_all",
        arity: 2,
        cost: 20,
        func: shim_internal_delete_all_2,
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
        function: "internal_select_delete",
        arity: 2,
        cost: 20,
        func: shim_internal_select_delete_2,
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
        function: "update_element",
        arity: 4,
        cost: 5,
        func: shim_update_element_4,
    },
    EtsBifEntry {
        module: "ets",
        function: "update_counter",
        arity: 4,
        cost: 5,
        func: shim_update_counter_4,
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
        function: "is_compiled_ms",
        arity: 1,
        cost: 5,
        func: shim_is_compiled_ms_1,
    },
    EtsBifEntry {
        module: "ets",
        function: "match_spec_run_r",
        arity: 3,
        cost: 20,
        func: shim_match_spec_run_r_3,
    },
    EtsBifEntry {
        module: "ets",
        function: "repair_continuation",
        arity: 2,
        cost: 5,
        func: shim_repair_continuation_2,
    },
    // ets:tab2file/2 -- serialize table to disk (OTP disk_log halt-log format).
    // OTP: lib/stdlib/src/ets.erl tab2file/2. Byte-faithful to C BEAM via the
    // erly-ets-snapshot writer; see shim_tab2file_2 / tab2file_write.
    EtsBifEntry {
        module: "ets",
        function: "tab2file",
        arity: 2,
        cost: 50,
        func: shim_tab2file_2,
    },
    // ets:tab2file/3 -- as /2 plus {extended_info,[object_count|md5sum]} (emits
    // the $end_of_table trailer) and the `sync` durability option.
    // OTP: lib/stdlib/src/ets.erl tab2file/3 + parse_ft_options/1.
    EtsBifEntry {
        module: "ets",
        function: "tab2file",
        arity: 3,
        cost: 50,
        func: shim_tab2file_3,
    },
    // ets:file2tab/1 -- restore table from disk (OTP disk_log halt-log format).
    // The exact inverse of tab2file above. Returns {ok, Tab} or {error, Reason}.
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
    by_arity: HashMap<u32, HashMap<&'static str, usize>>,
}

impl EtsBifTable {
    /// Build from [`ETS_BIF_REGISTRY`].
    pub fn new() -> Self {
        let mut by_arity: HashMap<u32, HashMap<&'static str, usize>> = HashMap::new();
        for (idx, entry) in ETS_BIF_REGISTRY.iter().enumerate() {
            let existing = by_arity
                .entry(entry.arity)
                .or_default()
                .insert(entry.function, idx);
            debug_assert!(
                existing.is_none(),
                "duplicate ETS BIF: ets:{}/{} at index {idx}",
                entry.function,
                entry.arity,
            );
        }
        Self { by_arity }
    }

    /// Look up an ETS BIF by function name and arity.
    ///
    /// Returns `Some(idx)` if registered, `None` otherwise. Callers must
    /// confirm `module == "ets"` before calling this.
    pub fn lookup(&self, function: &str, arity: u32) -> Option<usize> {
        self.by_arity
            .get(&arity)
            .and_then(|by_function| by_function.get(function))
            .copied()
    }

    /// Iterate the exact `ets` MFA surface admitted by this table.
    ///
    /// The module is fixed by the table contract. The order is unspecified;
    /// consumers assigning persistent positions must sort canonical identities.
    #[doc(hidden)]
    pub fn iter_native_mfas(&self) -> impl Iterator<Item = (&str, &str, u32)> + '_ {
        self.by_arity.iter().flat_map(|(&arity, functions)| {
            functions
                .keys()
                .copied()
                .map(move |function| ("ets", function, arity))
        })
    }

    /// Dispatch an ETS BIF call.
    ///
    /// Invokes `ETS_BIF_REGISTRY[idx].func` with `caller`, `args`, and
    /// the mutable `EtsRegistry`. Panics if `idx` is out of range (a
    /// programming error; the interpreter only passes valid indices).
    ///
    /// # Errors
    ///
    /// Propagates whatever [`Exception`] the invoked BIF returns -- each
    /// `ETS_BIF_REGISTRY` entry's `func` converts its
    /// [`EtsError`](crate::error::EtsError) via
    /// [`EtsError::into_exception`](crate::error::EtsError::into_exception),
    /// so the shape is the same `error:badarg` / `error:system_limit`
    /// mapping documented on [`EtsError`](crate::error::EtsError).
    ///
    /// # Panics
    ///
    /// Panics if `idx` is out of range for `ETS_BIF_REGISTRY`. This is an
    /// internal invariant: `idx` must come from a prior
    /// [`Self::lookup`] call against this same table, not from arbitrary
    /// caller-supplied input.
    pub fn dispatch(
        &self,
        idx: usize,
        caller: &DreamPid,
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
use dreamvm_error::{EtsFoldKind, NativeOutcome};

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
    by_arity: HashMap<u32, HashMap<&'static str, usize>>,
}

impl EtsHoBifTable {
    /// Build from [`ETS_HO_BIF_REGISTRY`].
    pub fn new() -> Self {
        let mut by_arity: HashMap<u32, HashMap<&'static str, usize>> = HashMap::new();
        for (idx, entry) in ETS_HO_BIF_REGISTRY.iter().enumerate() {
            let existing = by_arity
                .entry(entry.arity)
                .or_default()
                .insert(entry.function, idx);
            debug_assert!(
                existing.is_none(),
                "duplicate ETS HO-BIF: ets:{}/{} at index {idx}",
                entry.function,
                entry.arity,
            );
        }
        Self { by_arity }
    }

    /// Look up an ETS HO-BIF by function name and arity.
    ///
    /// Returns `Some(idx)` if registered, `None` otherwise. Callers must
    /// confirm `module == "ets"` before calling this.
    pub fn lookup(&self, function: &str, arity: u32) -> Option<usize> {
        self.by_arity
            .get(&arity)
            .and_then(|by_function| by_function.get(function))
            .copied()
    }

    /// Iterate the exact higher-order `ets` MFA surface admitted by this table.
    ///
    /// The module is fixed by the table contract. The order is unspecified;
    /// consumers assigning persistent positions must sort canonical identities.
    #[doc(hidden)]
    pub fn iter_native_mfas(&self) -> impl Iterator<Item = (&str, &str, u32)> + '_ {
        self.by_arity.iter().flat_map(|(&arity, functions)| {
            functions
                .keys()
                .copied()
                .map(move |function| ("ets", function, arity))
        })
    }

    /// The [`FoldKind`] for a resolved registry index.
    ///
    /// Callers use this to take the correctly-ordered snapshot from the
    /// `EtsRegistry` *before* invoking [`EtsHoBifTable::fold`], so the
    /// registry borrow is released before the fold fun re-enters dispatch.
    ///
    /// # Panics
    ///
    /// Panics if `idx` is out of range for `ETS_HO_BIF_REGISTRY`. This is an
    /// internal invariant: `idx` must come from a prior [`Self::lookup`] call
    /// against this same table, not from arbitrary caller-supplied input.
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
    /// `args` is the original `[Fun, Acc0, TableId]` slice and `objects` is the
    /// snapshot the caller took via `EtsRegistry::snapshot_foldl` /
    /// `snapshot_foldr` (matching the entry's [`FoldKind`]). Splitting the
    /// snapshot from the fold lets the caller drop its `&EtsRegistry` borrow
    /// before the fold fun runs, so the fun can re-enter the dispatch loop and
    /// reach `spawn`/`send`/`self`/other ETS ops without aliasing the table.
    /// `fold_kind` is the traversal direction (from the registry entry's
    /// [`FoldKind`], mapped to `EtsFoldKind` for the continuation).
    ///
    /// Generic over `P` (not `dyn`) because naming `P::Ctx<'_>` requires the
    /// concrete process type; the dispatch path monomorphizes this at the call
    /// site where `P` is known.
    ///
    /// Returns [`NativeOutcome::ApplyFunCall`] when running inside a real
    /// interpreter (the trap-and-resume path), or [`NativeOutcome::Return`]
    /// when all objects have been processed synchronously by a test adapter.
    ///
    /// # Errors
    ///
    /// On the synchronous test-adapter fallback path, propagates
    /// [`EtsError::BadArg`](crate::error::EtsError::BadArg) (converted to an
    /// [`Exception`] via
    /// [`EtsError::into_exception`](crate::error::EtsError::into_exception))
    /// when `P::apply_fun` fails to apply `Fun` to an object/accumulator
    /// pair.
    pub fn fold<P: BifProcess + ?Sized>(
        &self,
        proc: &mut P,
        ctx: Option<&mut P::Ctx<'_>>,
        args: &[Term],
        objects: Vec<Term>,
        fold_kind: EtsFoldKind,
    ) -> Result<NativeOutcome, Exception> {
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
    use dreamvm_term::ReprOwned;

    #[test]
    fn insert_trace_key_borrows_the_object_or_tuple_key() {
        let scalar = Term::int(7);
        assert!(std::ptr::eq(insert_trace_key(&scalar), &scalar));

        let object = Term::tuple(vec![Term::int(11), Term::int(13)]);
        let ReprView::Tuple(elements) = object.view() else {
            panic!("expected tuple");
        };
        assert!(std::ptr::eq(insert_trace_key(&object), &elements[0]));
    }

    // -----------------------------------------------------------------------
    // ETS_BIF_REGISTRY coverage
    // -----------------------------------------------------------------------

    #[test]
    fn registry_has_exactly_60_entries() {
        // 60 BIFs: new/2, insert/2, insert_new/2, all/0,
        // internal_request_all/0, lookup/2,
        // delete/1, delete/2, delete_object/2, member/2, tab2list/1,
        // first/1, next/2, last/1, prev/2, first_lookup/1, last_lookup/1,
        // next_lookup/2, prev_lookup/2, delete_all_objects/1,
        // internal_delete_all/2, info/1,
        // info/2, select/2, select/3, select/1, select_reverse/2,
        // select_reverse/3, select_reverse/1, slot/2, select_delete/2,
        // internal_select_delete/2,
        // match_delete/2, match_object/2, match_object/3, match_object/1,
        // match/2, match/3, match/1, select_replace/2, lookup_element/3,
        // lookup_element/4, give_away/3, update_element/3, update_element/4,
        // update_counter/3, update_counter/4, whereis/1, select_count/2,
        // rename/2, take/2, safe_fixtable/2, setopts/2, match_spec_compile/1,
        // is_compiled_ms/1, match_spec_run_r/3, repair_continuation/2,
        // tab2file/2, tab2file/3, file2tab/1.
        assert_eq!(
            ETS_BIF_REGISTRY.len(),
            60,
            "ETS_BIF_REGISTRY must contain exactly 60 entries"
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
    fn registry_exposes_the_otp_match_spec_run_bif() {
        let table = EtsBifTable::new();
        assert!(table.lookup("match_spec_run_r", 3).is_some());
        assert!(
            table.lookup("match_spec_run", 2).is_none(),
            "match_spec_run/2 belongs to stdlib ets.erl, not the native BIF table",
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

    #[test]
    fn lookup_borrows_runtime_function_names_from_static_keys() {
        let table = EtsBifTable::new();
        let runtime_name = String::from("lookup");
        let index = table.lookup(runtime_name.as_str(), 2).unwrap();

        assert_eq!(ETS_BIF_REGISTRY[index].function, runtime_name);
        assert!(
            table.by_arity[&2]
                .keys()
                .any(|function| std::ptr::eq(*function, ETS_BIF_REGISTRY[index].function)),
            "the dispatch index must retain the registry's static name",
        );
    }

    #[test]
    fn higher_order_lookup_borrows_runtime_function_names_from_static_keys() {
        let table = EtsHoBifTable::new();
        let runtime_name = String::from("foldl");
        let index = table.lookup(runtime_name.as_str(), 3).unwrap();

        assert_eq!(ETS_HO_BIF_REGISTRY[index].function, runtime_name);
        assert!(
            table.by_arity[&3]
                .keys()
                .any(|function| std::ptr::eq(*function, ETS_HO_BIF_REGISTRY[index].function)),
            "the dispatch index must retain the registry's static name",
        );
    }

    // -----------------------------------------------------------------------
    // ets:whereis/1 behaviour (OTP `erl_db.c::ets_whereis_1`)
    // -----------------------------------------------------------------------

    fn test_domain() -> &'static dreamvm_term::VmIdentityDomain {
        static DOMAIN: std::sync::OnceLock<dreamvm_term::VmIdentityDomain> =
            std::sync::OnceLock::new();
        DOMAIN.get_or_init(dreamvm_term::VmIdentityDomain::new)
    }

    fn caller_pid() -> DreamPid {
        test_domain().mint_pid(1, 0).expect("test caller")
    }

    fn atom_arg(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
    }

    fn make_ets() -> RwLock<EtsRegistry> {
        RwLock::new(EtsRegistry::new(test_domain().clone()))
    }

    #[test]
    fn whereis_returns_undefined_for_unknown_name() {
        let ets = make_ets();
        let res = shim_whereis_1(&caller_pid(), &[atom_arg("no_such_table")], &ets).unwrap();
        match res.into_repr_owned() {
            ReprOwned::Atom(idx) => assert_eq!(idx.atom().as_str(), "undefined"),
            other => panic!("expected `undefined` atom, got {other:?}"),
        }
    }

    #[test]
    fn whereis_resolves_named_table_to_tid() {
        // `ets:whereis/1` maps a name -> tid (that's the BIF's job).
        // N5: the tid is now an Erlang reference (OTP 27+,
        // `is_reference(ets:whereis(named))` is `true`), and that reference
        // resolves back to the same table for every op. This test pins both:
        // the whereis result is a reference, and it points at the created table.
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
        assert!(
            matches!(res.view(), ReprView::Ref(_)),
            "whereis must return a reference tid (N5), got {res:?}",
        );
        // The reference must resolve to the same table the name does.
        let by_ref = ets.read().unwrap().resolve(&res).expect("ref resolves");
        let by_name = ets
            .read()
            .unwrap()
            .get_by_name("logger_cfg")
            .expect("name resolves");
        assert_eq!(
            by_ref.id, by_name.id,
            "the whereis reference must point at the named table (id {created:?})",
        );
    }

    #[test]
    fn whereis_raises_badarg_for_non_atom() {
        let ets = make_ets();
        let err = shim_whereis_1(&caller_pid(), &[Term::int(42)], &ets).expect_err("badarg");
        assert!(
            format!("{err:?}").contains("badarg"),
            "non-atom whereis arg must raise badarg (got {err:?})",
        );
    }

    // -----------------------------------------------------------------------
    // ets:is_compiled_ms/1 -- recognise a compiled match-spec
    // -----------------------------------------------------------------------
    //
    // OTP `erl_db.c::ets_is_compiled_ms_1`: returns `true` iff the term is an
    // internal magic ref backed by a compiled match-prog binary, `false`
    // otherwise. The observable contract:
    //   is_compiled_ms(ets:match_spec_compile(MS)) =:= true
    //   is_compiled_ms(RawMatchSpecList)            =:= false
    //   is_compiled_ms(AnyOtherTerm)                =:= false
    // These tests drive the *registered* BIFs through the real EtsBifTable so
    // they exercise dispatch end-to-end (not an inner helper).

    /// Build the canonical raw match-spec list `[{'$1', [], ['$1']}]`.
    fn raw_match_spec() -> Term {
        let dollar1 = atom_arg("$1");
        let head = dollar1.clone();
        let guards = Term::nil();
        let body = Term::cons(dollar1, Term::nil());
        let clause = Term::tuple(vec![head, guards, body]);
        Term::cons(clause, Term::nil())
    }

    /// Resolve + dispatch `ets:<function>/<arity>` through the real BifTable.
    fn dispatch_ets(
        table: &EtsBifTable,
        ets: &RwLock<EtsRegistry>,
        function: &str,
        args: &[Term],
    ) -> Term {
        let idx = table
            .lookup(function, args.len() as u32)
            .unwrap_or_else(|| panic!("ets:{function}/{} must be registered", args.len()));
        table
            .dispatch(idx, &caller_pid(), args, ets)
            .unwrap_or_else(|e| panic!("ets:{function} dispatch raised: {e:?}"))
    }

    /// Resolve + dispatch a faulting `ets:<function>/<arity>` through the real
    /// BIF table.
    fn dispatch_ets_error(
        table: &EtsBifTable,
        ets: &RwLock<EtsRegistry>,
        function: &str,
        args: &[Term],
    ) -> Exception {
        let idx = table
            .lookup(function, args.len() as u32)
            .unwrap_or_else(|| panic!("ets:{function}/{} must be registered", args.len()));
        table.dispatch(idx, &caller_pid(), args, ets).unwrap_err()
    }

    fn assert_module_only_error_info(exception: &Exception) {
        let expected =
            Term::map_from_pairs(vec![(atom_arg("module"), atom_arg("erl_stdlib_errors"))]);
        assert_eq!(
            exception.top_frame_error_info.as_deref(),
            Some(&expected),
            "ETS badarg must carry EEP-54 module metadata",
        );
    }

    #[test]
    fn argument_validation_keeps_eep54_error_info() {
        let table = EtsBifTable::new();
        let ets = make_ets();
        let tid = {
            let mut registry = ets.write().unwrap();
            let id = registry
                .new_table(
                    atom_arg("error_info_limit"),
                    crate::TableOptions::default(),
                    caller_pid(),
                )
                .expect("create limit-validation table");
            registry.tid_term_for(id).expect("table tid")
        };
        let bad_limit = atom_arg("not_an_integer");
        let cases = [
            ("whereis", vec![Term::int(1)]),
            ("info", vec![Term::int(1), Term::int(2)]),
            ("select", vec![tid.clone(), Term::nil(), bad_limit.clone()]),
            (
                "select_reverse",
                vec![tid.clone(), Term::nil(), bad_limit.clone()],
            ),
            ("match", vec![tid.clone(), Term::nil(), bad_limit.clone()]),
            ("match_object", vec![tid, Term::nil(), bad_limit.clone()]),
            (
                "lookup_element",
                vec![Term::int(1), Term::int(1), bad_limit.clone()],
            ),
            (
                "lookup_element",
                vec![
                    Term::int(1),
                    Term::int(1),
                    bad_limit.clone(),
                    atom_arg("default"),
                ],
            ),
            (
                "give_away",
                vec![Term::int(1), atom_arg("not_a_pid"), Term::nil()],
            ),
            ("tab2file", vec![Term::int(1), Term::int(2)]),
            ("tab2file", vec![Term::int(1), Term::int(2), Term::int(3)]),
            ("file2tab", vec![Term::int(1)]),
        ];

        for (function, args) in cases {
            let exception = dispatch_ets_error(&table, &ets, function, &args);
            assert_module_only_error_info(&exception);
        }
    }

    fn is_true(t: &Term) -> bool {
        matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "true")
    }

    fn is_false(t: &Term) -> bool {
        matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "false")
    }

    #[test]
    fn is_compiled_ms_true_for_compiled_spec() {
        // is_compiled_ms(ets:match_spec_compile([{'$1',[],['$1']}])) =:= true
        let table = EtsBifTable::new();
        let ets = make_ets();
        let compiled = dispatch_ets(&table, &ets, "match_spec_compile", &[raw_match_spec()]);
        let res = dispatch_ets(&table, &ets, "is_compiled_ms", &[compiled]);
        assert!(
            is_true(&res),
            "is_compiled_ms(match_spec_compile(MS)) must be `true`, got {res:?}",
        );
    }

    #[test]
    fn is_compiled_ms_false_for_raw_spec_list() {
        // A raw (uncompiled) match-spec list must return `false` -- only the
        // compiled form is `true`. OTP-observable contract.
        let table = EtsBifTable::new();
        let ets = make_ets();
        let res = dispatch_ets(&table, &ets, "is_compiled_ms", &[raw_match_spec()]);
        assert!(
            is_false(&res),
            "is_compiled_ms(RawMatchSpecList) must be `false`, got {res:?}",
        );
    }

    #[test]
    fn is_compiled_ms_false_for_non_ms_terms() {
        // Integers, arbitrary tuples and binaries are never compiled MSs.
        let table = EtsBifTable::new();
        let ets = make_ets();
        for arg in [
            Term::int(42),
            Term::tuple(vec![atom_arg("a"), atom_arg("b")]),
            Term::binary(Vec::new()),
        ] {
            let res = dispatch_ets(&table, &ets, "is_compiled_ms", std::slice::from_ref(&arg));
            assert!(
                is_false(&res),
                "is_compiled_ms({arg:?}) must be `false`, got {res:?}",
            );
        }
    }

    #[test]
    fn is_compiled_ms_false_for_forged_wrapper_with_bad_spec() {
        // Under N5 the compiled MS is an opaque reference backed by the
        // registry side table; a user cannot forge it. A hand-built tuple
        // (the old `{'$dream_ms', _}` shape) never came out of
        // match_spec_compile/1, so it is not recognised -- exactly OTP's
        // "the magic ref always holds a valid program" guarantee.
        let table = EtsBifTable::new();
        let ets = make_ets();
        let forged = Term::tuple(vec![atom_arg("$dream_ms"), Term::int(7)]);
        let res = dispatch_ets(&table, &ets, "is_compiled_ms", &[forged]);
        assert!(
            is_false(&res),
            "is_compiled_ms(forged wrapper) must be `false`, got {res:?}",
        );
    }

    #[test]
    fn compiled_ms_still_runs_after_is_compiled_ms_check() {
        // Guard against any repr drift: a compiled MS recognised by
        // is_compiled_ms/1 must still execute through match_spec_run_r/3.
        let table = EtsBifTable::new();
        let ets = make_ets();
        let compiled = dispatch_ets(&table, &ets, "match_spec_compile", &[raw_match_spec()]);
        assert!(
            is_true(&dispatch_ets(
                &table,
                &ets,
                "is_compiled_ms",
                std::slice::from_ref(&compiled),
            )),
            "sanity: compiled MS must be recognised",
        );
        // match_spec_run_r([1,2], CompiledMS, []) -> [2,1] (body is ['$1']).
        let list = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
        let out = dispatch_ets(
            &table,
            &ets,
            "match_spec_run_r",
            &[list, compiled, Term::nil()],
        );
        let mut items = Vec::new();
        let mut cur = out;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(head, tail) => {
                    items.push(head.clone());
                    cur = tail.clone();
                }
                other => panic!("match_spec_run_r must return a proper list, got {other:?}"),
            }
        }
        assert_eq!(
            items,
            vec![Term::int(2), Term::int(1)],
            "compiled MS must still run after the is_compiled_ms check",
        );
    }

    #[test]
    fn repair_continuation_bad_shape_raises_wrapper_function_clause() {
        let table = EtsBifTable::new();
        let ets = make_ets();
        let args = vec![atom_arg("bad_continuation"), raw_match_spec()];
        let exception = dispatch_ets_error(&table, &ets, "repair_continuation", &args);

        assert!(matches!(exception.value.view(), ReprView::Atom(atom)
                if atom.atom().as_str() == "function_clause"));
        let (module, function, frame_args) = exception
            .synthetic_top_frame
            .as_deref()
            .expect("wrapper failure must identify ets:repair_continuation/2");
        assert!(matches!(module.view(), ReprView::Atom(atom) if atom.atom().as_str() == "ets"));
        assert!(matches!(function.view(), ReprView::Atom(atom)
                if atom.atom().as_str() == "repair_continuation"));
        assert_eq!(frame_args, &list_from_vec(args));
    }

    #[test]
    fn repair_continuation_bad_match_spec_keeps_compile_badarg_frame() {
        let table = EtsBifTable::new();
        let ets = make_ets();
        let ordinary_reference = Term::reference(
            test_domain()
                .mint_ref([902, 0, 0])
                .expect("ordinary reference"),
        );
        let shaped = Term::tuple(vec![
            atom_arg("fake_table"),
            Term::int(0),
            Term::int(0),
            ordinary_reference,
            Term::nil(),
            Term::int(0),
        ]);
        let bad_match_spec = atom_arg("bad_match_spec");
        let exception = dispatch_ets_error(
            &table,
            &ets,
            "repair_continuation",
            &[shaped, bad_match_spec.clone()],
        );

        assert!(matches!(exception.value.view(), ReprView::Atom(atom)
                if atom.atom().as_str() == "badarg"));
        let (module, function, frame_args) = exception
            .synthetic_top_frame
            .as_deref()
            .expect("match-spec failure must identify ets:match_spec_compile/1");
        assert!(matches!(module.view(), ReprView::Atom(atom) if atom.atom().as_str() == "ets"));
        assert!(matches!(function.view(), ReprView::Atom(atom)
                if atom.atom().as_str() == "match_spec_compile"));
        assert_eq!(frame_args, &list_from_vec(vec![bad_match_spec]));
    }

    #[test]
    fn match_spec_run_dispatch_threads_caller_pid_to_self() {
        // `ets:match_spec_run_r/3` is a BIF and must run under the calling
        // process context. This pins the registered `ets:*` dispatch path, not
        // only the direct `EtsRegistry` method.
        let table = EtsBifTable::new();
        let ets = make_ets();
        let caller = caller_pid();
        let caller_term = Term::pid(caller);

        let head = atom_arg("$1");
        let guard = Term::tuple(vec![
            atom_arg("=="),
            Term::tuple(vec![atom_arg("self")]),
            atom_arg("$1"),
        ]);
        let body = Term::cons(atom_arg("$1"), Term::nil());
        let spec = Term::cons(
            Term::tuple(vec![head, Term::cons(guard, Term::nil()), body]),
            Term::nil(),
        );
        let compiled = dispatch_ets(&table, &ets, "match_spec_compile", &[spec]);
        let list = Term::cons(caller_term.clone(), Term::cons(Term::int(99), Term::nil()));

        let out = dispatch_ets(
            &table,
            &ets,
            "match_spec_run_r",
            &[list, compiled, Term::nil()],
        );
        let items = crate::match_spec::term_to_list(&out).expect("result must be a proper list");

        assert_eq!(items, vec![caller_term]);
    }

    #[test]
    fn match_spec_run_r_uses_the_supplied_accumulator() {
        let table = EtsBifTable::new();
        let ets = make_ets();
        let compiled = dispatch_ets(&table, &ets, "match_spec_compile", &[raw_match_spec()]);
        let list = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
        let tail = atom_arg("tail");

        let out = dispatch_ets(
            &table,
            &ets,
            "match_spec_run_r",
            &[list, compiled, tail.clone()],
        );

        assert_eq!(
            out,
            Term::cons(Term::int(2), Term::cons(Term::int(1), tail)),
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
        match res.into_repr_owned() {
            ReprOwned::Atom(idx) => assert_eq!(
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
        match res.into_repr_owned() {
            ReprOwned::Atom(idx) => assert_eq!(
                idx.atom().as_str(),
                "undefined",
                "ets:info(missing) must return `undefined`",
            ),
            other => panic!("expected `undefined` atom, got {other:?}"),
        }
    }

    #[test]
    fn info_rejects_non_ets_identifiers_in_both_arities() {
        let ets = make_ets();
        let ordinary_reference = Term::reference(
            test_domain()
                .mint_ref([901, 0, 0])
                .expect("ordinary reference"),
        );
        let invalid = vec![
            Term::int(123),
            Term::tuple(vec![atom_arg("bad"), atom_arg("id")]),
            Term::binary(vec![1]),
            Term::nil(),
            Term::cons(atom_arg("bad"), Term::nil()),
            ordinary_reference,
        ];

        for table in invalid {
            let one = shim_info_1(&caller_pid(), std::slice::from_ref(&table), &ets)
                .expect_err("invalid info/1 identifier must raise badarg");
            assert!(
                format!("{one:?}").contains("badarg"),
                "info/1 must reject {table:?}"
            );
            let two = shim_info_2(&caller_pid(), &[table.clone(), atom_arg("size")], &ets)
                .expect_err("invalid info/2 identifier must raise badarg");
            assert!(
                format!("{two:?}").contains("badarg"),
                "info/2 must reject {table:?}"
            );
        }
    }

    #[test]
    fn info_returns_undefined_for_a_stale_real_ets_tid() {
        let ets = make_ets();
        let tid = shim_new_2(
            &caller_pid(),
            &[atom_arg("stale_info_tid"), Term::nil()],
            &ets,
        )
        .expect("create anonymous table");
        shim_delete_1(&caller_pid(), std::slice::from_ref(&tid), &ets)
            .expect("delete anonymous table");

        let one = shim_info_1(&caller_pid(), std::slice::from_ref(&tid), &ets)
            .expect("stale ETS tid is structurally valid");
        let two = shim_info_2(&caller_pid(), &[tid, atom_arg("size")], &ets)
            .expect("stale ETS tid is structurally valid");
        assert!(matches!(one.view(), ReprView::Atom(atom) if atom.atom().as_str() == "undefined"));
        assert!(matches!(two.view(), ReprView::Atom(atom) if atom.atom().as_str() == "undefined"));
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
        match res.into_repr_owned() {
            ReprOwned::Atom(idx) => assert_eq!(idx.atom().as_str(), "set"),
            other => panic!("expected `set` atom for type info, got {other:?}"),
        }
    }

    fn list_arg(items: Vec<Term>) -> Term {
        list_from_vec(items)
    }

    /// `file2tab/1` with a real OTP-generated `.ets` fixture (disk_log halt-log
    /// format produced by C BEAM OTP 29.0.5) reconstructs the table with the
    /// correct objects and metadata.
    ///
    /// Fixture: `tests/fixtures/dream_test_table.ets`
    /// Generated on OTP 29.0.5 via:
    ///   T = ets:new(dream_test_table, [set, public, {keypos, 1}])
    ///   ets:insert(T, {a, 1, hello})
    ///   ets:insert(T, {b, 2, world})
    ///   ets:insert(T, {c, 3, <<1,2,3>>})
    ///   ets:tab2file(T, "dream_test_table.ets", [{extended_info, [object_count, md5sum]}])
    ///
    /// Verified: file2tab restores exactly 3 objects, each as a 3-tuple with the
    /// right key; the table type is `set`, protection is `public`, keypos is 1.
    ///
    /// This is the BEAM-compat red-before-green test (ADR 0008): the old
    /// DREAM-native reader returned an error or wrong objects on this file;
    /// the OTP-faithful reader via erly-ets-snapshot returns the correct table.
    #[test]
    fn file2tab_reads_otp_generated_fixture() {
        // Locate the fixture relative to the crate root (CARGO_MANIFEST_DIR).
        let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set");
        let fixture =
            std::path::PathBuf::from(manifest).join("tests/fixtures/dream_test_table.ets");
        let path_str = fixture
            .to_str()
            .expect("fixture path must be valid UTF-8")
            .to_owned();

        let ets = make_ets();
        let filename = list_arg(path_str.bytes().map(|b| Term::int(b as i64)).collect());

        let result = shim_file2tab_1(&caller_pid(), &[filename], &ets)
            .expect("file2tab must succeed on OTP-generated fixture");

        let tid = match result.view() {
            ReprView::Tuple(t) if t.len() == 2 => {
                assert!(
                    matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "file2tab must return {{ok, Tid}}"
                );
                t[1].clone()
            }
            other => panic!("file2tab must return {{ok, Tid}}, got {other:?}"),
        };
        assert!(
            matches!(tid.view(), ReprView::Ref(_)) && tid.magic_payload().is_some(),
            "unnamed restore must return an ETS magic-reference tid, got {tid:?}"
        );

        // The fixture has 3 objects: {a,1,hello}, {b,2,world}, {c,3,<<1,2,3>>}.
        let info_of = |key: &str| -> Term {
            shim_info_2(&caller_pid(), &[tid.clone(), atom_arg(key)], &ets).unwrap()
        };
        let is_atom =
            |t: &Term, s: &str| matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == s);

        // Table metadata.
        assert!(is_atom(&info_of("type"), "set"), "type must be set");
        assert!(
            is_atom(&info_of("protection"), "public"),
            "protection must be public"
        );
        assert!(
            matches!(info_of("keypos").view(), ReprView::Int(1)),
            "keypos must be 1"
        );
        assert!(
            matches!(info_of("size").view(), ReprView::Int(3)),
            "size must be 3"
        );

        // Object content: verify all three rows are present via lookup.
        let lookup = |key: Term| -> Vec<Term> {
            let result = shim_lookup_2(&caller_pid(), &[tid.clone(), key], &ets).unwrap();
            let mut rows = Vec::new();
            let mut cur = result;
            loop {
                match cur.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(h, t) => {
                        rows.push(h.clone());
                        cur = t.clone();
                    }
                    _ => panic!("lookup must return a list"),
                }
            }
            rows
        };

        let rows_a = lookup(atom_arg("a"));
        assert_eq!(rows_a.len(), 1, "key `a` must have one row");
        // Row is {a, 1, hello}.
        match rows_a[0].view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                assert!(is_atom(&elems[0], "a"), "row[0] must be atom `a`");
                assert!(
                    matches!(elems[1].view(), ReprView::Int(1)),
                    "row[1] must be integer 1"
                );
                assert!(is_atom(&elems[2], "hello"), "row[2] must be atom `hello`");
            }
            other => panic!("row for key `a` must be a 3-tuple, got {other:?}"),
        }

        let rows_c = lookup(atom_arg("c"));
        assert_eq!(rows_c.len(), 1, "key `c` must have one row");
        // Row is {c, 3, <<1,2,3>>}.
        match rows_c[0].view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                assert!(is_atom(&elems[0], "c"), "row[0] must be atom `c`");
                assert!(
                    matches!(elems[1].view(), ReprView::Int(3)),
                    "row[1] must be integer 3"
                );
                assert!(
                    matches!(elems[2].view(), ReprView::Binary(b) if b == [1u8, 2, 3].as_slice()),
                    "row[2] must be binary <<1,2,3>>"
                );
            }
            other => panic!("row for key `c` must be a 3-tuple, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // ets:tab2file/2,3 -- OTP-faithful writer (erly-ets-snapshot)
    // -----------------------------------------------------------------------

    /// Build a charlist filename Term from a path string (OTP file names are
    /// charlists; `flatten_charlist_or_binary` accepts either).
    fn filename_arg(path: &str) -> Term {
        list_arg(path.bytes().map(|b| Term::int(b as i64)).collect())
    }

    /// Create a `[set, public, {keypos,1}]` table named `dream_test_table`,
    /// insert the three fixture objects, and return its tid.
    fn make_fixture_table(ets: &RwLock<EtsRegistry>) -> Term {
        let opts = list_arg(vec![
            atom_arg("set"),
            atom_arg("public"),
            Term::tuple(vec![atom_arg("keypos"), Term::int(1)]),
        ]);
        let tid = shim_new_2(&caller_pid(), &[atom_arg("dream_test_table"), opts], ets)
            .expect("create table");
        let insert = |obj: Term| {
            shim_insert_2(&caller_pid(), &[tid.clone(), obj], ets).expect("insert");
        };
        insert(Term::tuple(vec![
            atom_arg("a"),
            Term::int(1),
            atom_arg("hello"),
        ]));
        insert(Term::tuple(vec![
            atom_arg("b"),
            Term::int(2),
            atom_arg("world"),
        ]));
        insert(Term::tuple(vec![
            atom_arg("c"),
            Term::int(3),
            Term::binary(vec![1u8, 2, 3]),
        ]));
        tid
    }

    /// `tab2file/2` then `file2tab/1` round-trips objects and metadata: a table
    /// dumped by DREAM reads back through DREAM's own OTP-faithful reader with
    /// identical type/protection/keypos/size and the same objects. This is the
    /// format-symmetry the old DREAM-native writer broke (it wrote a format
    /// `file2tab` could not read).
    #[test]
    fn tab2file_file2tab_round_trips_objects_and_metadata() {
        let dir = std::env::temp_dir().join(format!("dream_t2f_rt_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("rt.ets");
        let path_str = path.to_str().unwrap().to_owned();

        let ets = make_ets();
        let tid = make_fixture_table(&ets);

        // Dump via tab2file/2 (no trailer).
        let ok = shim_tab2file_2(&caller_pid(), &[tid.clone(), filename_arg(&path_str)], &ets)
            .expect("tab2file/2 must succeed");
        assert!(
            matches!(ok.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "tab2file must return ok"
        );

        // Restore into a fresh registry via file2tab/1.
        let ets2 = make_ets();
        let result = shim_file2tab_1(&caller_pid(), &[filename_arg(&path_str)], &ets2)
            .expect("file2tab must read DREAM-written file");
        let tid2 = match result.view() {
            ReprView::Tuple(t) if t.len() == 2 => t[1].clone(),
            other => panic!("file2tab must return {{ok, Tid}}, got {other:?}"),
        };
        assert!(
            matches!(tid2.view(), ReprView::Ref(_)) && tid2.magic_payload().is_some(),
            "unnamed round-trip must return an ETS magic-reference tid"
        );

        let info_of = |key: &str| -> Term {
            shim_info_2(&caller_pid(), &[tid2.clone(), atom_arg(key)], &ets2).unwrap()
        };
        let is_atom =
            |t: &Term, s: &str| matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == s);

        assert!(is_atom(&info_of("type"), "set"), "type round-trips");
        assert!(
            is_atom(&info_of("protection"), "public"),
            "protection round-trips"
        );
        assert!(
            matches!(info_of("keypos").view(), ReprView::Int(1)),
            "keypos round-trips"
        );
        assert!(
            matches!(info_of("size").view(), ReprView::Int(3)),
            "size round-trips (3 objects)"
        );

        // Every object reads back with its exact value.
        let lookup_one = |key: Term| -> Term {
            let list = shim_lookup_2(&caller_pid(), &[tid2.clone(), key], &ets2).unwrap();
            match list.view() {
                ReprView::Cons(h, _) => h.clone(),
                other => panic!("lookup must yield one row, got {other:?}"),
            }
        };
        match lookup_one(atom_arg("c")).view() {
            ReprView::Tuple(e) if e.len() == 3 => {
                assert!(matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "c"));
                assert!(matches!(e[1].view(), ReprView::Int(3)));
                assert!(
                    matches!(e[2].view(), ReprView::Binary(b) if b == [1u8,2,3].as_slice()),
                    "binary value round-trips byte-for-byte"
                );
            }
            other => panic!("row c must be a 3-tuple, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `tab2file/2` -> `file2tab/1` round-trips `write_concurrency` in its full
    /// tri-state form. OTP writes `ets:info(T, write_concurrency)` into the
    /// header and re-applies it verbatim on restore (`ets.erl::create_tab`,
    /// `{write_concurrency, _}=Wcc -> [Wcc | ...]`), so a table dumped with
    /// `auto` or an explicit lock count reads back reporting the same value --
    /// not collapsed to a bool.
    #[test]
    fn tab2file_file2tab_round_trips_write_concurrency() {
        let dir = std::env::temp_dir().join(format!("dream_t2f_wc_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");

        // (requested write_concurrency value, expected ets:info after restore).
        // Explicit N=128 stays 128 (already a power of two above the 64 floor),
        // proving the count -- not just its presence -- survives the round-trip.
        let explicit = || {
            Term::tuple(vec![
                atom_arg("debug_hash_fixed_number_of_locks"),
                Term::int(128),
            ])
        };
        let cases: Vec<(Term, Term)> = vec![
            (atom_arg("true"), atom_arg("true")),
            (atom_arg("false"), atom_arg("false")),
            (atom_arg("auto"), atom_arg("auto")),
            (explicit(), explicit()),
        ];

        for (idx, (requested, expected)) in cases.into_iter().enumerate() {
            let path = dir.join(format!("wc_{idx}.ets"));
            let path_str = path.to_str().unwrap().to_owned();

            let ets = make_ets();
            let opts = list_arg(vec![
                atom_arg("set"),
                atom_arg("public"),
                Term::tuple(vec![atom_arg("write_concurrency"), requested.clone()]),
            ]);
            let tid =
                shim_new_2(&caller_pid(), &[atom_arg("wc_rt"), opts], &ets).expect("create table");

            let ok = shim_tab2file_2(&caller_pid(), &[tid, filename_arg(&path_str)], &ets)
                .expect("tab2file/2 must succeed");
            assert!(
                matches!(ok.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "tab2file must return ok for {requested:?}"
            );

            let ets2 = make_ets();
            let result = shim_file2tab_1(&caller_pid(), &[filename_arg(&path_str)], &ets2)
                .expect("file2tab must read DREAM-written file");
            let tid2 = match result.view() {
                ReprView::Tuple(t) if t.len() == 2 => t[1].clone(),
                other => panic!("file2tab must return {{ok, Tid}}, got {other:?}"),
            };

            let got =
                shim_info_2(&caller_pid(), &[tid2, atom_arg("write_concurrency")], &ets2).unwrap();
            assert_eq!(
                got, expected,
                "write_concurrency {requested:?} must round-trip through tab2file/file2tab"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Byte-differential (ADR 0008): the object items DREAM writes are
    /// byte-identical to the object items in the committed OTP fixture.
    ///
    /// The fixture `dream_test_table.ets` was produced by C BEAM OTP 29.0.5.
    /// We decode its disk_log items via `erly_disk_log::parse_segment`, drop
    /// the header (item 0) and the `$end_of_table` trailer, and compare each
    /// object item's raw ETF payload against DREAM's `encode_with_prefix` of
    /// the same logical object. Equality proves DREAM's term encoder produces
    /// the exact bytes C BEAM's `term_to_binary` does for stored ETS objects.
    ///
    /// The header item's *field ordering* differs (OTP emits the full
    /// `ets:info/1` proplist order; the erly writer emits a canonical order
    /// `file2tab` reads order-independently), so the whole-file byte-match is
    /// not asserted; the object encoding is the load-bearing wire contract.
    #[test]
    fn tab2file_object_items_are_byte_identical_to_otp_fixture() {
        use erly_etf::encode_with_prefix;

        let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
        let fixture =
            std::path::PathBuf::from(manifest).join("tests/fixtures/dream_test_table.ets");
        let bytes = std::fs::read(&fixture).expect("read fixture");

        // Decode the OTP fixture's disk_log items and keep just the object
        // payloads (skip header item 0 and the $end_of_table trailer).
        let segment = erly_disk_log::parse_segment(&bytes).expect("parse fixture segment");
        let mut otp_object_payloads: Vec<Vec<u8>> = Vec::new();
        for (idx, entry) in segment.entries().enumerate() {
            let entry = entry.expect("decode fixture item");
            if idx == 0 {
                continue; // header tuple
            }
            // Trailer: ['$end_of_table', _].
            if matches!(&entry.term,
                erly_etf::Term::List { elements, .. }
                    if matches!(elements.first(), Some(erly_etf::Term::Atom(a)) if a.as_str() == "$end_of_table"))
            {
                continue;
            }
            let start = entry.payload_offset as usize;
            let end = start + entry.payload_size as usize;
            otp_object_payloads.push(bytes[start..end].to_vec());
        }
        assert_eq!(otp_object_payloads.len(), 3, "fixture has 3 object items");

        // Encode the same three logical objects through DREAM's term encoder.
        let dream_objs = [
            Term::tuple(vec![
                atom_arg("c"),
                Term::int(3),
                Term::binary(vec![1, 2, 3]),
            ]),
            Term::tuple(vec![atom_arg("b"), Term::int(2), atom_arg("world")]),
            Term::tuple(vec![atom_arg("a"), Term::int(1), atom_arg("hello")]),
        ];
        let dream_payloads: Vec<Vec<u8>> = dream_objs
            .iter()
            .map(|t| {
                let etf = dreamvm_etf::dream_to_etf(t).expect("encode object");
                encode_with_prefix(&etf)
            })
            .collect();

        // ETS hash-table iteration order is unspecified, so match as sets.
        for dp in &dream_payloads {
            assert!(
                otp_object_payloads.contains(dp),
                "DREAM object ETF {dp:02x?} must byte-match an OTP fixture object item",
            );
        }
        for op in &otp_object_payloads {
            assert!(
                dream_payloads.contains(op),
                "OTP fixture object item {op:02x?} must be reproduced by DREAM's encoder",
            );
        }
    }

    /// `tab2file/3` with `{extended_info, [object_count, md5sum]}` writes a
    /// trailer that self-verifies: the snapshot re-parses with a `{count, N}`
    /// matching the object count and an md5 covering header+objects per OTP's
    /// `md5terms/2` formula (ets.erl:2911-2960). This proves DREAM computes the
    /// OTP md5 over the byte-correct header+object ETF stream.
    #[test]
    fn tab2file_3_extended_info_trailer_self_verifies() {
        let dir = std::env::temp_dir().join(format!("dream_t2f_ext_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("ext.ets");
        let path_str = path.to_str().unwrap().to_owned();

        let ets = make_ets();
        let tid = make_fixture_table(&ets);

        let opts = list_arg(vec![Term::tuple(vec![
            atom_arg("extended_info"),
            list_arg(vec![atom_arg("object_count"), atom_arg("md5sum")]),
        ])]);
        shim_tab2file_3(
            &caller_pid(),
            &[tid.clone(), filename_arg(&path_str), opts],
            &ets,
        )
        .expect("tab2file/3 must succeed");

        let snapshot = erly_ets_snapshot::open(&path_str).expect("DREAM file must parse");
        assert_eq!(snapshot.objects().len(), 3, "three objects written");
        assert!(
            snapshot.verify_count(),
            "trailer {{count, N}} must match the actual object count"
        );
        assert_eq!(
            snapshot.verify_md5(),
            Some(true),
            "trailer md5 must verify over header+object ETF bytes (OTP md5terms formula)"
        );
        // Header metadata survives the round-trip.
        let header = snapshot.header();
        assert_eq!(header.kind, erly_ets_snapshot::EtsKind::Set);
        assert_eq!(header.protection, erly_ets_snapshot::EtsProtection::Public);
        assert_eq!(header.keypos, 1);
        assert_eq!(header.size, 3);
        // The header carries the table's creation-name even for an unnamed
        // table (the fixture's `ets:new(dream_test_table, ...)`), matching OTP's
        // tab2file header `name` and `ets:info(T, name)`. The `named_table` flag
        // (asserted in tab2file_named_table_round_trips below) is what
        // distinguishes a genuinely-named dump; the name atom is always present.
        assert_eq!(header.name.as_str(), "dream_test_table");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `tab2file/3` rejects an unrecognised option with `{error, {unknown_option, Opt}}`,
    /// mirroring OTP `ets.erl::parse_ft_options/1`.
    #[test]
    fn tab2file_3_unknown_option_errors() {
        let ets = make_ets();
        let tid = make_fixture_table(&ets);
        let bogus = list_arg(vec![Term::tuple(vec![
            atom_arg("not_a_real_option"),
            atom_arg("whatever"),
        ])]);
        let err = shim_tab2file_3(
            &caller_pid(),
            &[tid, filename_arg("/tmp/never.ets"), bogus],
            &ets,
        )
        .expect("unknown option must return an ordinary error tuple");
        assert!(
            format!("{err:?}").contains("unknown_option"),
            "result must carry unknown_option (got {err:?})"
        );
    }

    /// A `named_table` dump carries the table's name atom in the header and
    /// `file2tab` restores it as a registered named table.
    #[test]
    fn tab2file_named_table_round_trips_name() {
        let dir = std::env::temp_dir().join(format!("dream_t2f_named_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("named.ets");
        let path_str = path.to_str().unwrap().to_owned();

        let ets = make_ets();
        let opts = list_arg(vec![atom_arg("named_table"), atom_arg("set")]);
        // Named tables return the atom name from ets:new (not the tid).
        let _ = shim_new_2(&caller_pid(), &[atom_arg("cfg_table"), opts], &ets)
            .expect("create named table");
        shim_insert_2(
            &caller_pid(),
            &[
                atom_arg("cfg_table"),
                Term::tuple(vec![atom_arg("k"), Term::int(7)]),
            ],
            &ets,
        )
        .expect("insert");

        shim_tab2file_2(
            &caller_pid(),
            &[atom_arg("cfg_table"), filename_arg(&path_str)],
            &ets,
        )
        .expect("tab2file/2 on named table");

        let snapshot = erly_ets_snapshot::open(&path_str).expect("parse");
        assert_eq!(snapshot.header().name.as_str(), "cfg_table");
        assert!(snapshot.header().named_table, "named_table flag set");

        // file2tab restores the named table; whereis finds it by name.
        let ets2 = make_ets();
        let restored = shim_file2tab_1(&caller_pid(), &[filename_arg(&path_str)], &ets2)
            .expect("file2tab on named-table dump");
        let restored_handle = match restored.view() {
            ReprView::Tuple(elements) if elements.len() == 2 => elements[1].clone(),
            other => panic!("file2tab must return {{ok, Table}}, got {other:?}"),
        };
        assert!(
            matches!(restored_handle.view(), ReprView::Atom(a)
                if a.atom().as_str() == "cfg_table"),
            "named restore must return its name atom"
        );
        let rows = shim_lookup_2(&caller_pid(), &[restored_handle, atom_arg("k")], &ets2)
            .expect("returned named handle must address restored contents");
        assert!(matches!(rows.view(), ReprView::Cons(_, _)));
        let resolved = shim_whereis_1(&caller_pid(), &[atom_arg("cfg_table")], &ets2).unwrap();
        assert!(
            !matches!(resolved.view(), ReprView::Atom(a) if a.atom().as_str() == "undefined"),
            "restored named table must be resolvable by name"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // -----------------------------------------------------------------------
    // ets:info/2 -- unknown key raises badarg (not undefined)
    //
    // OTP 29.0.5: `ets:info(T, no_such_key)` raises `error:badarg` when the
    // table exists but the key is not a valid info key. Previously DREAM was
    // returning `undefined` for both "no such key" (should be badarg) and
    // "no such table" (should be undefined). These are distinct cases:
    //   - table exists + unknown key -> badarg
    //   - table does not exist -> undefined (already correct, see B2 tests)
    //
    // OTP source: `erl_db.c::ets_info_2` -- the BIF switches on a table of
    // known atoms (`am_type`, `am_size`, `am_id`, ...). Any atom not in that
    // table falls through to BIF_ERROR(BADARG). Verified on OTP 29.0.5:
    //   T = ets:new(t,[]), catch ets:info(T, no_such_key)  -> {'EXIT',{badarg,...}}
    // -----------------------------------------------------------------------

    #[test]
    fn info_2_unknown_key_on_live_table_raises_badarg() {
        // OTP: ets:info(T, no_such_key) -> badarg when T is a live table.
        // Before fix: returned `undefined` (wrong -- masked real type errors).
        // The table is looked up by its reference tid; an unnamed table is not
        // reachable by atom name so we use the tid returned by ets:new/2.
        let ets = make_ets();
        let opts = list_arg(vec![atom_arg("set")]);
        let tid = shim_new_2(&caller_pid(), &[atom_arg("t"), opts], &ets).expect("create table");
        let err = shim_info_2(&caller_pid(), &[tid, atom_arg("no_such_key")], &ets)
            .expect_err("ets:info(T, bad_key) must raise badarg for a live table");
        assert!(
            format!("{err:?}").contains("badarg"),
            "error must be badarg, got {err:?}",
        );
    }

    #[test]
    fn info_2_unknown_key_on_dead_table_returns_undefined() {
        // OTP: ets:info(DeadRef, unknown_key) -> undefined (table is gone).
        // Distinguish from the live-table-unknown-key case above.
        let ets = make_ets();
        // Return undefined for an atom name that was never registered.
        let res = shim_info_2(
            &caller_pid(),
            &[atom_arg("never_existed_xyz"), atom_arg("no_such_key")],
            &ets,
        )
        .expect("ets:info on missing table must not raise");
        assert!(
            matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "undefined"),
            "dead-table unknown-key path must return `undefined`, got {res:?}",
        );
    }

    // -----------------------------------------------------------------------
    // ets:info(T, id) -- returns the reference tid, not an integer
    //
    // OTP 27+: the `id` info key returns the same reference term that
    // `ets:new/2` returned -- a `#Ref<...>` that satisfies `is_reference/1`.
    // Previously DREAM was returning `Term::int(self.id as i64)` (the internal
    // numeric `TableId`), so `is_reference(ets:info(T, id))` returned `false`.
    //
    // OTP source: `erl_db.c::ets_info_2` `am_id` case: `RETVAL(tb->common.id)`
    // where `tb->common.id` is the magic-ref tid (the same atom/ref the BIF
    // returned to the caller). Verified on OTP 29.0.5:
    //   T = ets:new(t,[]), true = is_reference(ets:info(T, id)), T =:= ets:info(T, id).
    // -----------------------------------------------------------------------

    #[test]
    fn info_2_id_returns_reference_tid_not_integer() {
        // OTP: ets:info(T, id) =:= T (the same reference) and is_reference/1.
        // Before fix: returned an integer (the internal numeric table id).
        let ets = make_ets();
        let tid = shim_new_2(
            &caller_pid(),
            &[atom_arg("t"), list_arg(vec![atom_arg("set")])],
            &ets,
        )
        .expect("ets:new/2 must succeed");
        // The tid returned by new/2 must be a reference (N5 / magic-ref).
        assert!(
            matches!(tid.view(), ReprView::Ref(_)),
            "ets:new/2 must return a reference tid, got {tid:?}",
        );
        let id_info = shim_info_2(&caller_pid(), &[tid.clone(), atom_arg("id")], &ets)
            .expect("ets:info(T, id) must succeed");
        // Must be a reference (is_reference(ets:info(T, id)) =:= true).
        assert!(
            matches!(id_info.view(), ReprView::Ref(_)),
            "ets:info(T, id) must return a reference, got {id_info:?}",
        );
        // Must be the same reference as the tid (T =:= ets:info(T, id)).
        assert_eq!(
            tid, id_info,
            "ets:info(T, id) must equal the table tid (T =:= ets:info(T, id))",
        );
    }
}
