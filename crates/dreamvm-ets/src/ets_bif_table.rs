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
//! # MFA surface (22 BIFs)
//!
//! Covers the OTP `ets:*` BIFs exercised by OTP behaviours and Phoenix at v0.4:
//! `new/2`, `insert/2`, `lookup/2`, `delete/1`, `delete/2`, `delete_object/2`,
//! `member/2`, `tab2list/1`, `first/1`, `next/2`, `last/1`, `prev/2`,
//! `info/1`, `info/2`, `select/2`, `match_object/2`, `match/2`,
//! `lookup_element/3`, `lookup_element/4`, `give_away/3`,
//! `update_element/3`, `update_counter/3`.
//!
//! OTP source for each BIF is cited in `dreamvm-ets::registry`.
//!
//! # Layer
//!
//! This module lives in `dreamvm-ets` (layer 7). It is consumed by
//! `dreamvm-interp` (layer 7) via the same-layer DAG rule (ADR 0001).

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Pid as ErlPid;

use crate::registry::{EtsRegistry, parse_table_options};
use crate::table::atom_term;

// ---------------------------------------------------------------------------
// EtsBifFn
// ---------------------------------------------------------------------------

/// Function pointer type for ETS BIFs.
///
/// Carries the calling process's `ErlPid`, the argument slice, and a mutable
/// reference to the VM's `EtsRegistry`. The registry is the single per-VM
/// table-of-tables; BIF bodies call methods on it.
pub type EtsBifFn =
    fn(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception>;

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

fn shim_new_2(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let opts = parse_table_options(&args[1]).map_err(|e| e.into_exception())?;
    let id = ets
        .new_table(args[0].clone(), opts, caller.clone())
        .map_err(|e| e.into_exception())?;
    Ok(id.to_term())
}

fn shim_insert_2(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.insert(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())?;
    Ok(atom_term("true"))
}

fn shim_lookup_2(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.lookup(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_delete_1(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.delete(&args[0], caller).map_err(|e| e.into_exception())
}

fn shim_delete_2(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.delete_key(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_delete_object_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.delete_object(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_member_2(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.member(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_tab2list_1(
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.tab2list(&args[0], caller)
        .map_err(|e| e.into_exception())
}

fn shim_first_1(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.first(&args[0], caller).map_err(|e| e.into_exception())
}

fn shim_next_2(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.next(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_last_1(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.last(&args[0], caller).map_err(|e| e.into_exception())
}

fn shim_prev_2(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.prev(&args[0], caller, args[1].clone())
        .map_err(|e| e.into_exception())
}

fn shim_info_1(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    ets.info_all(&args[0], caller)
        .map_err(|e| e.into_exception())
}

fn shim_info_2(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let key_str = match &args[1].0 {
        Repr::Atom(idx) => idx.atom().as_str().to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    ets.info_item(&args[0], caller, &key_str)
        .map_err(|e| e.into_exception())
}

fn shim_select_2(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.select(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_match_object_2(
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.match_object(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_match_2(caller: &ErlPid, args: &[Term], ets: &mut EtsRegistry) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    ets.match_pattern(&args[0], caller, &args[1])
        .map_err(|e| e.into_exception())
}

fn shim_lookup_element_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let pos = match &args[2].0 {
        Repr::Int(n) if *n >= 1 => *n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    ets.lookup_element(&args[0], caller, args[1].clone(), pos)
        .map_err(|e| e.into_exception())
}

fn shim_lookup_element_default_4(
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    let pos = match &args[2].0 {
        Repr::Int(n) if *n >= 1 => *n as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    ets.lookup_element_default(&args[0], caller, args[1].clone(), pos, args[3].clone())
        .map_err(|e| e.into_exception())
}

fn shim_give_away_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let new_owner = match &args[1].0 {
        Repr::Pid(p) => p.inner().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    ets.give_away(&args[0], caller, new_owner, args[2].clone())
        .map_err(|e| e.into_exception())
}

fn shim_update_element_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.update_element(&args[0], caller, args[1].clone(), &args[2])
        .map_err(|e| e.into_exception())
}

fn shim_update_counter_3(
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.update_counter(&args[0], caller, args[1].clone(), &args[2], None)
        .map_err(|e| e.into_exception())
}

// ---------------------------------------------------------------------------
// ETS_BIF_REGISTRY
// ---------------------------------------------------------------------------

/// Static ETS BIF registry: 22 BIFs covering the OTP `ets:*` surface
/// needed for v0.4 OTP-behaviour and Phoenix acceptance.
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
        ets: &mut EtsRegistry,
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
// EtsHoBifFn / EtsHoBifEntry / EtsHoBifTable
//
// Higher-order ETS BIFs: ets:foldl/3 and ets:foldr/3.
//
// These BIFs take a fun argument and must call it via `BifProcess::apply_fun`.
// They cannot use the regular `EtsBifFn` type because that does not carry a
// `&mut dyn BifProcess` parameter.
//
// The dispatch signature carries both `&mut dyn BifProcess` (for fun
// application) and `&mut EtsRegistry` (for table access).  The caller PID is
// derived from the args slice (`args[1]` is the table id; the ETS registry
// does the owner check) but the *calling process* PID for ownership purposes
// is passed separately as `caller`.
//
// OTP citations:
// - ets:foldl/3: lib/stdlib/src/ets.erl lines 2487-2508.
// - ets:foldr/3: lib/stdlib/src/ets.erl lines 2529-2550.
// ---------------------------------------------------------------------------

use dreamvm_bif_traits::{BifCtx, BifProcess};

/// Function pointer type for higher-order ETS BIFs.
///
/// Carries `&mut dyn BifProcess` for fun application, an
/// `Option<&mut dyn BifCtx>` (the calling slot's process-BIF context,
/// threaded through to `apply_fun` so the fun body can reach
/// `spawn/send/ets/lists/maps`), the caller's `ErlPid` for ownership
/// checks, the argument slice, and `&mut EtsRegistry` for table access.
pub type EtsHoBifFn = fn(
    proc: &mut dyn BifProcess,
    ctx: Option<&mut dyn BifCtx>,
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception>;

/// A single higher-order ETS BIF registration entry.
pub struct EtsHoBifEntry {
    /// Always `"ets"`.
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost.
    pub cost: u32,
    /// The BIF function pointer.
    pub func: EtsHoBifFn,
}

// ---------------------------------------------------------------------------
// Shims for ets:foldl/3 and ets:foldr/3
// ---------------------------------------------------------------------------

/// ets:foldl(Fun, Acc0, Table) -> Acc1.
///
/// OTP: lib/stdlib/src/ets.erl::foldl/3.
/// Args: [Fun, Acc0, TableId].
fn shim_foldl_3(
    proc: &mut dyn BifProcess,
    ctx: Option<&mut dyn BifCtx>,
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.foldl(proc, ctx, &args[2], caller, &args[0], args[1].clone())
        .map_err(|e| e.into_exception())
}

/// ets:foldr(Fun, Acc0, Table) -> Acc1.
///
/// OTP: lib/stdlib/src/ets.erl::foldr/3.
/// Args: [Fun, Acc0, TableId].
fn shim_foldr_3(
    proc: &mut dyn BifProcess,
    ctx: Option<&mut dyn BifCtx>,
    caller: &ErlPid,
    args: &[Term],
    ets: &mut EtsRegistry,
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    ets.foldr(proc, ctx, &args[2], caller, &args[0], args[1].clone())
        .map_err(|e| e.into_exception())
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
        func: shim_foldl_3,
    },
    EtsHoBifEntry {
        module: "ets",
        function: "foldr",
        arity: 3,
        cost: 20,
        func: shim_foldr_3,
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

    /// Dispatch an ETS HO-BIF call.
    ///
    /// Invokes `ETS_HO_BIF_REGISTRY[idx].func` with the process handle,
    /// opaque `BifCtx`, caller PID, args, and mutable `EtsRegistry`.
    /// Panics if `idx` is out of range (a programming error).
    pub fn dispatch(
        &self,
        idx: usize,
        proc: &mut dyn BifProcess,
        ctx: Option<&mut dyn BifCtx>,
        caller: &ErlPid,
        args: &[Term],
        ets: &mut EtsRegistry,
    ) -> Result<Term, Exception> {
        let entry = ETS_HO_BIF_REGISTRY.get(idx).unwrap_or_else(|| {
            panic!(
                "EtsHoBifTable index {idx} out of range (registry len {})",
                ETS_HO_BIF_REGISTRY.len()
            )
        });
        (entry.func)(proc, ctx, caller, args, ets)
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
    fn registry_has_exactly_22_entries() {
        // 22 BIFs: new/2, insert/2, lookup/2, delete/1, delete/2,
        // delete_object/2, member/2, tab2list/1, first/1, next/2,
        // last/1, prev/2, info/1, info/2, select/2, match_object/2,
        // match/2, lookup_element/3, lookup_element/4, give_away/3,
        // update_element/3, update_counter/3.
        assert_eq!(
            ETS_BIF_REGISTRY.len(),
            22,
            "ETS_BIF_REGISTRY must contain exactly 22 entries"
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
    fn lookup_nonexistent_returns_none() {
        let table = EtsBifTable::new();
        assert!(
            table.lookup("does_not_exist", 99).is_none(),
            "lookup for an unregistered function must return None"
        );
    }

    #[test]
    fn all_22_entries_resolve_by_fa() {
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
}
