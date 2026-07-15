//! `erlang:memory/0` and `erlang:memory/1` BIF handlers.
//!
//! Each call captures the VM-local aggregates once, then projects every
//! requested category from that snapshot. The process-table walk reports its
//! actual work to the runtime-intercept accounting seam.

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

/// One VM-local memory snapshot.
///
/// DREAM does not have ERTS's allocator counters. These fields are therefore
/// estimates from the state this VM does own, captured together so related
/// categories cannot disagree merely because they were recomputed separately.
///
/// Per-category sources:
/// - `processes` / `processes_used`: walk `ProcessTable`, sum
///   `heap.young_len() + heap.old_len()` per process and multiply by the
///   host word size. `processes` = capacity; `processes_used` = same (DREAM
///   does not yet track the used/capacity split inside each generation).
/// - `atom` / `atom_used`: `AtomTable::len()` * average-atom-bytes estimate
///   (16 bytes: 8-byte header + ~8 chars average). `atom_used` == `atom`.
/// - `binary`: no refc binary allocator exists yet; returns 0.
/// - `code`: `module_table.len()` * module-size estimate (4 KiB).
/// - `ets`: `EtsRegistry::table_count()` * per-table estimate (4 KiB metadata).
///   This is a floor; actual table data lives on the Rust heap and is not
///   tracked by DREAM's allocator.
/// - `total`: sum of processes + system.
/// - `system`: total - processes.
///
/// OTP source: `erts/preloaded/src/erlang.erl::memory/0` + `au_mem_data` +
/// `aa_mem_data`.
pub(crate) struct MemorySnapshot {
    processes: u64,
    atom: u64,
    binary: u64,
    code: u64,
    ets: u64,
    process_entries_visited: u32,
}

impl MemorySnapshot {
    pub(crate) fn capture(ctx: &ProcessBifCtx<'_>) -> Self {
        // `memory_stats` owns the one O(n_processes) pass. It iterates process
        // values directly, avoiding the old pid reconstruction + second lookup.
        let process_stats = ctx.table.memory_stats();
        let word_size = (usize::BITS / 8) as u64;
        let processes = (process_stats.total_heap_words as u64).saturating_mul(word_size);
        let atom = (ctx.atom_table.len() as u64).saturating_mul(16);
        let code = ctx
            .module_table
            .as_ref()
            .map_or(0, |modules| (modules.len() as u64).saturating_mul(4096));
        let ets = ctx.ets_registry.as_ref().map_or(0, |registry| {
            (registry
                .read()
                .expect("ets registry lock poisoned")
                .table_count() as u64)
                .saturating_mul(4096)
        });

        Self {
            processes,
            atom,
            // Binaries currently live directly in terms. Reporting their
            // aggregate would require a second deep walk over every live term.
            binary: 0,
            code,
            ets,
            process_entries_visited: u32::try_from(process_stats.process_count).unwrap_or(u32::MAX),
        }
    }

    pub(crate) fn bytes(&self, category: &str) -> u64 {
        let system = self
            .atom
            .saturating_add(self.binary)
            .saturating_add(self.code)
            .saturating_add(self.ets);
        match category {
            "total" => self.processes.saturating_add(system),
            "processes" | "processes_used" => self.processes,
            "system" => system,
            "atom" | "atom_used" => self.atom,
            "binary" => self.binary,
            "code" => self.code,
            "ets" => self.ets,
            _ => 0,
        }
    }

    pub(crate) fn process_entries_visited(&self) -> u32 {
        self.process_entries_visited
    }
}

// ---------------------------------------------------------------------------
// erlang:memory/{0,1} dispatch arms
// ---------------------------------------------------------------------------

/// Dispatch `erlang:memory/0` -> `[{Type, Bytes}]`.
///
/// OTP: `erts/preloaded/src/erlang.erl::memory/0`.
pub(crate) struct MemoryDispatch {
    pub(crate) result: Result<Term, Exception>,
    pub(crate) extra_reductions: u32,
}

pub(crate) fn dispatch_memory_0(ctx: &mut ProcessBifCtx<'_>) -> MemoryDispatch {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
    let snapshot = MemorySnapshot::capture(ctx);
    let mut pairs: Vec<Term> = MEMORY_CATEGORIES
        .iter()
        .map(|cat| {
            let bytes = snapshot.bytes(cat);
            Term::tuple(vec![atom(cat), Term::from(bytes as i64)])
        })
        .collect();
    // Build proplist in reverse so cons-building preserves order.
    let mut list = Term::nil();
    for pair in pairs.drain(..).rev() {
        list = Term::cons(pair, list);
    }
    MemoryDispatch {
        result: Ok(list),
        extra_reductions: snapshot.process_entries_visited(),
    }
}

/// Dispatch `erlang:memory/1` -> `non_neg_integer() | [{Type, Bytes}]`.
///
/// OTP: `erts/preloaded/src/erlang.erl::memory/1`. Accepts a single category
/// atom (returns an integer) or a list of category atoms (returns a proplist).
/// Unrecognised categories raise `badarg`.
pub(crate) fn dispatch_memory_1(args: &[Term], ctx: &mut ProcessBifCtx<'_>) -> MemoryDispatch {
    match args[0].view() {
        ReprView::Atom(a) => {
            // OTP gathers allocator data before validating the category atom.
            let snapshot = MemorySnapshot::capture(ctx);
            let cat = a.atom().as_str().to_string();
            let result = if MEMORY_CATEGORIES.contains(&cat.as_str()) {
                Ok(Term::from(snapshot.bytes(&cat) as i64))
            } else {
                Err(Exception::badarg_no_interner())
            };
            MemoryDispatch {
                result,
                extra_reductions: snapshot.process_entries_visited(),
            }
        }
        ReprView::Nil | ReprView::Cons(_, _) => {
            // OTP gathers once for every list-shaped argument, including `[]`,
            // then projects each requested category from that same data.
            let snapshot = MemorySnapshot::capture(ctx);
            // List of category atoms -> [{Category, Bytes}]
            let mut cur = args[0].clone();
            let mut pairs: Vec<Term> = Vec::new();
            let result = loop {
                match cur.into_repr_owned() {
                    ReprOwned::Nil => break Ok(()),
                    ReprOwned::Cons(cell_h, cell_t) => {
                        let (head, tail) = (cell_h, cell_t);
                        let cat = match head.view() {
                            ReprView::Atom(a) => a.atom().as_str().to_string(),
                            _ => break Err(Exception::badarg_no_interner()),
                        };
                        if !MEMORY_CATEGORIES.contains(&cat.as_str()) {
                            break Err(Exception::badarg_no_interner());
                        }
                        let bytes = snapshot.bytes(&cat);
                        pairs.push(Term::tuple(vec![
                            Term::atom(
                                erly_symbols::Atom::from_utf8(cat.as_bytes()).expect("atom"),
                            ),
                            Term::from(bytes as i64),
                        ]));
                        cur = tail;
                    }
                    // OTP's private `memory_1/2` has no improper-tail clause.
                    _ => break Err(Exception::function_clause_no_interner()),
                }
            };
            let result = result.map(|()| {
                let mut list = Term::nil();
                for pair in pairs.into_iter().rev() {
                    list = Term::cons(pair, list);
                }
                list
            });
            MemoryDispatch {
                result,
                extra_reductions: snapshot.process_entries_visited(),
            }
        }
        // OTP's unguarded fallback does not start the allocator gather.
        _ => MemoryDispatch {
            result: Err(Exception::badarg_no_interner()),
            extra_reductions: 0,
        },
    }
}

// ---------------------------------------------------------------------------
// erlang:memory differential battery (vs OTP 29.0.1).
//
// Memory byte counts are runtime/host-dependent and DREAM-specific (there is
// no ERTS allocator), so these assert the key set, value types, and the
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
                .result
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
            let list = super::dispatch_memory_0(ctx).result.unwrap();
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
            let list = super::dispatch_memory_0(ctx).result.unwrap();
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
            let list = super::dispatch_memory_0(ctx).result.unwrap();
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
            let list = super::dispatch_memory_0(ctx).result.unwrap();
            let pairs = proplist_pairs(&list);
            for (cat, expected) in pairs {
                let atom = Term::atom(erly_symbols::Atom::from_utf8(cat.as_bytes()).expect("atom"));
                let v = super::dispatch_memory_1(&[atom], ctx)
                    .result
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
            let res = super::dispatch_memory_1(&[arg], ctx).result.unwrap();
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
            let res = super::dispatch_memory_1(&[bogus], ctx).result;
            assert!(res.is_err(), "unknown memory/1 category must raise badarg");
        });
    }

    /// Every projected category shares one process snapshot. The reported work
    /// is the two entries visited, not four scans for `memory/0` or one scan per
    /// item in the list form.
    #[test]
    fn memory_calls_charge_one_process_table_walk() {
        with_ctx(|ctx| {
            let all = super::dispatch_memory_0(ctx);
            assert_eq!(all.extra_reductions, 2);

            let atom =
                |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));
            let repeated = Term::cons(
                atom("processes"),
                Term::cons(atom("total"), Term::cons(atom("processes"), Term::nil())),
            );
            let selected = super::dispatch_memory_1(&[repeated], ctx);
            assert_eq!(selected.extra_reductions, 2);

            // OTP gathers before returning the empty projection too.
            let empty = super::dispatch_memory_1(&[Term::nil()], ctx);
            assert_eq!(empty.extra_reductions, 2);
        });
    }

    #[test]
    fn memory_1_improper_list_raises_function_clause_like_otp() {
        with_ctx(|ctx| {
            let total = Term::atom(erly_symbols::Atom::from_utf8(b"total").expect("static atom"));
            let bad_tail = Term::atom(erly_symbols::Atom::from_utf8(b"bad").expect("static atom"));
            let outcome = super::dispatch_memory_1(&[Term::cons(total, bad_tail)], ctx);
            let exception = outcome.result.expect_err("improper list must raise");
            assert!(
                matches!(exception.value.view(), ReprView::Atom(a) if a.atom().as_str() == "function_clause"),
                "OTP's private memory_1/2 has no improper-tail clause"
            );
            assert_eq!(outcome.extra_reductions, 2);
        });
    }

    #[test]
    fn memory_1_non_list_badarg_does_not_scan() {
        with_ctx(|ctx| {
            let outcome = super::dispatch_memory_1(&[Term::from(42_i64)], ctx);
            assert!(outcome.result.is_err());
            assert_eq!(outcome.extra_reductions, 0);
        });
    }
}
