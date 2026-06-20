//! `erlang:memory/0` and `erlang:memory/1` BIF handlers.
//!
//! Provides `MEMORY_CATEGORIES`, `memory_bytes`, `dispatch_memory_0`, and
//! `dispatch_memory_1`. `system_info_value` uses `memory_bytes` for its
//! `"memory"` key; both live under `dispatch/` and cross-reference via the
//! module path.

use dreamvm_error::Exception;
use dreamvm_term::{ReprOwned, ReprView, Term};

use crate::ProcessBifCtx;

// ---------------------------------------------------------------------------
// Memory categories (shared by memory/0, memory/1, and system_info(memory))
// ---------------------------------------------------------------------------

/// Recognised `erlang:memory/1` category atoms.
///
/// OTP source: `erts/preloaded/src/erlang.erl`, type `memory_type()`.
pub(crate) const MEMORY_CATEGORIES: &[&str] = &[
    "total",
    "processes",
    "processes_used",
    "system",
    "atom",
    "atom_used",
    "binary",
    "code",
    "ets",
];

/// Compute the byte estimate for a single `erlang:memory/1` category.
///
/// Design: honest best-effort. Where the substrate does not yet track a number
/// precisely, return 0 and emit a one-time `tracing::debug!` so a developer
/// running with `RUST_LOG=debug` can see the gap. Never fabricate numbers.
///
/// Per-category sources:
/// - `processes` / `processes_used`: walk `ProcessTable`, sum
///   `heap.young_len() + heap.old_len()` per process and multiply by the
///   host word size. `processes` = capacity; `processes_used` = same (DREAM
///   does not yet track the used/capacity split inside each generation).
/// - `atom` / `atom_used`: `AtomTable::len()` * average-atom-bytes estimate
///   (16 bytes: 8-byte header + ~8 chars average). `atom_used` == `atom`.
/// - `binary`: substrate absent at v0.6 (no refc binary allocator); returns 0.
/// - `code`: `module_table.len()` * module-size estimate (4 KiB).
/// - `ets`: `EtsRegistry::table_count()` * per-table estimate (4 KiB metadata).
///   This is a floor; actual table data lives on the Rust heap and is not
///   tracked by DREAM's allocator.
/// - `total`: sum of processes + system.
/// - `system`: total - processes.
///
/// OTP source: `erts/preloaded/src/erlang.erl::memory/0` + `au_mem_data` +
/// `aa_mem_data`.
pub(crate) fn memory_bytes(category: &str, ctx: &ProcessBifCtx<'_>) -> u64 {
    let word_size = (usize::BITS / 8) as u64;

    // Processes: sum young_len + old_len across all live processes.
    let process_bytes = || -> u64 {
        ctx.table
            .iter_pids()
            .filter_map(|pid| ctx.table.get(&pid))
            .map(|p| ((p.heap.young_len() + p.heap.old_len()) as u64) * word_size)
            .sum()
    };

    // Atom bytes: AtomTable::len() * 16-byte estimate per atom.
    // OTP tracks this precisely via the allocator; DREAM uses a heuristic.
    let atom_bytes = || -> u64 { (ctx.atom_table.len() as u64) * 16 };

    // Code bytes: module table entry count * 4 KiB estimate.
    let code_bytes = || -> u64 {
        ctx.module_table
            .as_ref()
            .map(|mt| (mt.len() as u64) * 4096)
            .unwrap_or(0)
    };

    // ETS bytes: table count * 4 KiB metadata estimate (table data untracked).
    let ets_bytes = || -> u64 {
        ctx.ets_registry
            .as_ref()
            .map(|r| (r.read().expect("ets registry lock poisoned").table_count() as u64) * 4096)
            .unwrap_or(0)
    };

    match category {
        "processes" | "processes_used" => process_bytes(),
        "atom" | "atom_used" => atom_bytes(),
        "binary" => {
            // No refc binary allocator at v0.6; binaries live directly in Term
            // Repr::Binary (inline clone semantics). Tracking their total size
            // requires walking every live term -- too expensive per call.
            tracing::debug!(
                "erlang:memory(binary): substrate absent; returning 0. \
                 Track refc binary total when a dedicated allocator lands."
            );
            0
        }
        "code" => code_bytes(),
        "ets" => ets_bytes(),
        "system" => {
            let procs = process_bytes();
            let total = procs + atom_bytes() + code_bytes() + ets_bytes();
            total.saturating_sub(procs)
        }
        "total" => process_bytes() + atom_bytes() + code_bytes() + ets_bytes(),
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// erlang:memory/{0,1} dispatch arms
// ---------------------------------------------------------------------------

/// Dispatch `erlang:memory/0` -> `[{Type, Bytes}]`.
///
/// OTP: `erts/preloaded/src/erlang.erl::memory/0`.
pub(crate) fn dispatch_memory_0(ctx: &mut ProcessBifCtx<'_>) -> Option<Result<Term, Exception>> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let mut pairs: Vec<Term> = MEMORY_CATEGORIES
        .iter()
        .map(|cat| {
            let bytes = memory_bytes(cat, ctx);
            Term::tuple(vec![atom(cat), Term::from(bytes as i64)])
        })
        .collect();
    // Build proplist in reverse so cons-building preserves order.
    let mut list = Term::nil();
    for pair in pairs.drain(..).rev() {
        list = Term::cons(pair, list);
    }
    Some(Ok(list))
}

/// Dispatch `erlang:memory/1` -> `non_neg_integer() | [{Type, Bytes}]`.
///
/// OTP: `erts/preloaded/src/erlang.erl::memory/1`. Accepts a single category
/// atom (returns an integer) or a list of category atoms (returns a proplist).
/// Unrecognised categories raise `badarg`.
pub(crate) fn dispatch_memory_1(
    args: &[Term],
    ctx: &mut ProcessBifCtx<'_>,
) -> Option<Result<Term, Exception>> {
    match args[0].view() {
        ReprView::Atom(a) => {
            let cat = a.atom().as_str().to_string();
            match MEMORY_CATEGORIES.iter().find(|&&c| c == cat.as_str()) {
                Some(_) => {
                    let bytes = memory_bytes(&cat, ctx);
                    Some(Ok(Term::from(bytes as i64)))
                }
                None => Some(Err(Exception::badarg_no_interner())),
            }
        }
        ReprView::Nil => Some(Ok(Term::nil())),
        ReprView::Cons(_, _) => {
            // List of category atoms -> [{Category, Bytes}]
            let mut cur = args[0].clone();
            let mut pairs: Vec<Term> = Vec::new();
            loop {
                match cur.into_repr_owned() {
                    ReprOwned::Nil => break,
                    ReprOwned::Cons(cell_h, cell_t) => {
                        let (head, tail) = (cell_h, cell_t);
                        let cat = match head.view() {
                            ReprView::Atom(a) => a.atom().as_str().to_string(),
                            _ => return Some(Err(Exception::badarg_no_interner())),
                        };
                        if !MEMORY_CATEGORIES.contains(&cat.as_str()) {
                            return Some(Err(Exception::badarg_no_interner()));
                        }
                        let bytes = memory_bytes(&cat, ctx);
                        pairs.push(Term::tuple(vec![
                            Term::atom(
                                erly_symbols::Atom::from_utf8(cat.as_bytes()).expect("atom"),
                            ),
                            Term::from(bytes as i64),
                        ]));
                        cur = tail;
                    }
                    _ => return Some(Err(Exception::badarg_no_interner())),
                }
            }
            let mut list = Term::nil();
            for pair in pairs.into_iter().rev() {
                list = Term::cons(pair, list);
            }
            Some(Ok(list))
        }
        _ => Some(Err(Exception::badarg_no_interner())),
    }
}

// ---------------------------------------------------------------------------
// erlang:memory differential battery (vs OTP 29.0.1).
//
// Memory byte counts are runtime/host-dependent and DREAM-specific (no ERTS
// allocator at v0.6), so these assert the KEY SET, value TYPES, and the
// INVARIANTS OTP guarantees -- never exact numbers.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::ProcessBifTable;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::{ReprView, Term};

    use super::MEMORY_CATEGORIES;
    use crate::ProcessBifCtx;

    /// Run `body` with a minimal ctx that has a couple of live processes so
    /// `memory(processes)` is non-trivial.
    fn with_ctx<R>(body: impl FnOnce(&mut ProcessBifCtx<'_>) -> R) -> R {
        let atom_table = Arc::new(AtomTable::default());
        let mut process_table = ProcessTable::new(Arc::clone(&atom_table));
        let _p1 = process_table.spawn(SpawnOpts::default());
        let _p2 = process_table.spawn(SpawnOpts::default());
        let process_bif_table = ProcessBifTable::new();
        let mut ctx = ProcessBifCtx::for_test(&mut process_table, &process_bif_table, &atom_table);
        body(&mut ctx)
    }

    /// Collect the `[{Atom, Int}]` proplist `memory/0` returns into pairs.
    fn proplist_pairs(t: &Term) -> Vec<(String, i64)> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(h, tail) => {
                    let ReprView::Tuple(elems) = h.view() else {
                        panic!("memory/0 element must be a 2-tuple, got {:?}", h.view());
                    };
                    assert_eq!(elems.len(), 2, "memory/0 element must be {{Type, Bytes}}");
                    let ReprView::Atom(a) = elems[0].view() else {
                        panic!("memory/0 key must be an atom");
                    };
                    let ReprView::Int(n) = elems[1].view() else {
                        panic!("memory/0 value must be an integer");
                    };
                    out.push((a.atom().as_str().to_string(), n));
                    let next = tail.clone();
                    cur = next;
                }
                other => panic!("memory/0 must be a proper list, got {other:?}"),
            }
        }
        out
    }

    /// `erlang:memory/0`'s key set must match OTP 29.0.1 exactly:
    ///   `[total, processes, processes_used, system, atom, atom_used,
    ///     binary, code, ets]`.
    /// A missing or extra key is a BEAM-compat divergence.
    #[test]
    fn memory_0_key_set_matches_otp() {
        with_ctx(|ctx| {
            let list = super::dispatch_memory_0(ctx)
                .expect("memory/0 returns Some")
                .expect("memory/0 does not raise");
            let pairs = proplist_pairs(&list);
            let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
            // OTP order: total, processes, processes_used, system, atom,
            // atom_used, binary, code, ets.
            assert_eq!(
                keys, MEMORY_CATEGORIES,
                "memory/0 key set/order must match OTP 29.0.1"
            );
        });
    }

    /// All `memory/0` values must be non-negative integers.
    #[test]
    fn memory_0_values_are_non_negative() {
        with_ctx(|ctx| {
            let list = super::dispatch_memory_0(ctx).unwrap().unwrap();
            for (k, v) in proplist_pairs(&list) {
                assert!(v >= 0, "memory({k}) must be >= 0, got {v}");
            }
        });
    }

    /// OTP guarantees `total == processes + system`. A broken sum is the
    /// likeliest real divergence on this surface.
    #[test]
    fn memory_total_equals_processes_plus_system() {
        with_ctx(|ctx| {
            let list = super::dispatch_memory_0(ctx).unwrap().unwrap();
            let pairs = proplist_pairs(&list);
            let get = |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| *v).unwrap();
            assert_eq!(
                get("total"),
                get("processes") + get("system"),
                "OTP invariant total == processes + system must hold"
            );
        });
    }

    /// OTP guarantees `atom_used =< atom`.
    #[test]
    fn memory_atom_used_le_atom() {
        with_ctx(|ctx| {
            let list = super::dispatch_memory_0(ctx).unwrap().unwrap();
            let pairs = proplist_pairs(&list);
            let get = |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| *v).unwrap();
            assert!(
                get("atom_used") <= get("atom"),
                "atom_used ({}) must be =< atom ({})",
                get("atom_used"),
                get("atom")
            );
        });
    }

    /// `erlang:memory/1` with a single category atom returns an integer that
    /// agrees with the corresponding `memory/0` proplist entry.
    #[test]
    fn memory_1_single_atom_returns_integer_matching_memory_0() {
        with_ctx(|ctx| {
            let list = super::dispatch_memory_0(ctx).unwrap().unwrap();
            let pairs = proplist_pairs(&list);
            for (cat, expected) in pairs {
                let atom = Term::atom(erly_symbols::Atom::from_utf8(cat.as_bytes()).expect("atom"));
                let v = super::dispatch_memory_1(&[atom], ctx)
                    .expect("memory/1 returns Some")
                    .expect("memory/1 does not raise for a valid category");
                match v.view() {
                    ReprView::Int(n) => assert_eq!(
                        n, expected,
                        "memory({cat}) (integer form) must match the memory/0 entry"
                    ),
                    other => panic!("memory({cat}) must be an integer, got {other:?}"),
                }
            }
        });
    }

    /// `erlang:memory/1` with a list of categories returns a `[{Type, Bytes}]`
    /// proplist restricted to those categories.
    #[test]
    fn memory_1_list_returns_filtered_proplist() {
        with_ctx(|ctx| {
            let atom =
                |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
            let arg = Term::cons(atom("total"), Term::cons(atom("atom"), Term::nil()));
            let res = super::dispatch_memory_1(&[arg], ctx).unwrap().unwrap();
            let keys: Vec<String> = proplist_pairs(&res).into_iter().map(|(k, _)| k).collect();
            assert_eq!(keys, vec!["total".to_string(), "atom".to_string()]);
        });
    }

    /// `erlang:memory/1` with an unrecognised category raises `badarg`
    /// (matching OTP). DREAM must not silently return 0.
    #[test]
    fn memory_1_unknown_category_raises_badarg() {
        with_ctx(|ctx| {
            let bogus = Term::atom(erly_symbols::Atom::from_utf8(b"not_a_category").expect("atom"));
            let res = super::dispatch_memory_1(&[bogus], ctx).expect("returns Some");
            assert!(res.is_err(), "unknown memory/1 category must raise badarg");
        });
    }
}
