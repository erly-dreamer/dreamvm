//! `erlang:memory/0` and `erlang:memory/1` BIF handlers.
//!
//! Provides `MEMORY_CATEGORIES`, `memory_bytes`, `dispatch_memory_0`, and
//! `dispatch_memory_1`. `system_info_value` uses `memory_bytes` for its
//! `"memory"` key; both live under `dispatch/` and cross-reference via the
//! module path.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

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
            Term(Repr::Tuple(Box::new(vec![
                atom(cat),
                Term::from(bytes as i64),
            ])))
        })
        .collect();
    // Build proplist in reverse so cons-building preserves order.
    let mut list = Term(Repr::Nil);
    for pair in pairs.drain(..).rev() {
        list = Term(Repr::Cons(Box::new((pair, list))));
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
    match &args[0].0 {
        Repr::Atom(a) => {
            let cat = a.atom().as_str().to_string();
            match MEMORY_CATEGORIES.iter().find(|&&c| c == cat.as_str()) {
                Some(_) => {
                    let bytes = memory_bytes(&cat, ctx);
                    Some(Ok(Term::from(bytes as i64)))
                }
                None => Some(Err(Exception::badarg_no_interner())),
            }
        }
        Repr::Nil => Some(Ok(Term(Repr::Nil))),
        Repr::Cons(_) => {
            // List of category atoms -> [{Category, Bytes}]
            let mut cur = args[0].clone();
            let mut pairs: Vec<Term> = Vec::new();
            loop {
                match cur.into_repr() {
                    Repr::Nil => break,
                    Repr::Cons(cell) => {
                        let (head, tail) = *cell;
                        let cat = match &head.0 {
                            Repr::Atom(a) => a.atom().as_str().to_string(),
                            _ => return Some(Err(Exception::badarg_no_interner())),
                        };
                        if !MEMORY_CATEGORIES.contains(&cat.as_str()) {
                            return Some(Err(Exception::badarg_no_interner()));
                        }
                        let bytes = memory_bytes(&cat, ctx);
                        pairs.push(Term(Repr::Tuple(Box::new(vec![
                            Term::atom(
                                erly_symbols::Atom::from_utf8(cat.as_bytes()).expect("atom"),
                            ),
                            Term::from(bytes as i64),
                        ]))));
                        cur = tail;
                    }
                    _ => return Some(Err(Exception::badarg_no_interner())),
                }
            }
            let mut list = Term(Repr::Nil);
            for pair in pairs.into_iter().rev() {
                list = Term(Repr::Cons(Box::new((pair, list))));
            }
            Some(Ok(list))
        }
        _ => Some(Err(Exception::badarg_no_interner())),
    }
}
