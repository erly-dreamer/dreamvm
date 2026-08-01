//! Allocation shape of the stepwise `ets:first/1` + `ets:next/2` walk.
//!
//! A stepwise traversal returns one key per step, so a full walk of an N-key
//! table must allocate O(N) -- the copy-out of each key into the caller's arena
//! and nothing else. This test pins that: it counts allocations for a walk of
//! `KEYS` keys and asserts the per-step count stays in the handful the copy-out
//! needs, so a future change that starts building a per-step intermediate (a
//! collected key vector, a snapshot, a per-step scan buffer) fails here rather
//! than being discovered as a memory regression under load.
//!
//! It is deliberately a per-step BOUND, not an exact count: the copy-out cost
//! of a key is a property of `Term`, not of the traversal, and pinning it
//! exactly would make this test fail on unrelated term-representation work.

use std::alloc::System;
use std::hint::black_box;

use dreamvm_ets::{AccessMode, EtsRegistry, TableOptions, TableType};
use dreamvm_term::{Pid as ErlPid, Term, VmIdentityDomain};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// Keys walked. Large enough that a per-step scan would show up as a quadratic
/// allocation count if a scan ever started allocating, small enough to be fast.
const KEYS: i64 = 5_000;

/// Allocations a single `next/2` step is allowed. One key copy-out is the
/// budget; the slack covers `Term`'s own representation choices.
const MAX_ALLOCS_PER_STEP: usize = 4;

fn test_domain() -> &'static VmIdentityDomain {
    static DOMAIN: std::sync::OnceLock<VmIdentityDomain> = std::sync::OnceLock::new();
    DOMAIN.get_or_init(VmIdentityDomain::new)
}

fn atom_term(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("test atom"))
}

fn owner() -> ErlPid {
    test_domain().mint_pid(1, 0).expect("test pid")
}

/// A registry holding one named table of `table_type` prefilled with `{K, K}`
/// for `K` in `0..KEYS`.
fn prefilled(name: &str, table_type: TableType, read_concurrency: bool) -> (EtsRegistry, Term) {
    let mut reg = EtsRegistry::new(test_domain().clone());
    let opts = TableOptions {
        table_type,
        access: AccessMode::Public,
        named_table: true,
        read_concurrency,
        ..TableOptions::default()
    };
    reg.new_table(atom_term(name), opts, owner())
        .expect("table creation");
    let tid = atom_term(name);
    for k in 0..KEYS {
        reg.insert(
            &tid,
            &owner(),
            Term::tuple(vec![Term::int(k), Term::int(k)]),
        )
        .expect("prefill insert");
    }
    (reg, tid)
}

/// Walk the whole table with `first/1` + `next/2`, asserting every key is seen
/// exactly once and returning the number of `next/2` steps taken.
fn full_walk(reg: &EtsRegistry, tid: &Term) -> usize {
    let eot = atom_term("$end_of_table");
    let owner = owner();
    let mut steps = 0usize;
    let mut key = reg.first(tid, &owner).expect("first");
    while key != eot {
        steps += 1;
        key = reg.next(tid, &owner, key).expect("next");
    }
    steps
}

fn assert_walk_allocates_per_step(name: &str, table_type: TableType, read_concurrency: bool) {
    let (reg, tid) = prefilled(name, table_type, read_concurrency);

    // Warm: the first walk may fault in lazily-built state (arena chunks, the
    // named-table resolve path). The measured walk is the second.
    assert_eq!(full_walk(&reg, &tid), KEYS as usize);

    let region = Region::new(GLOBAL);
    let steps = black_box(full_walk(black_box(&reg), black_box(&tid)));
    let stats = region.change();

    assert_eq!(steps, KEYS as usize, "{name}: walk must see every key once");
    let budget = steps * MAX_ALLOCS_PER_STEP;
    assert!(
        stats.allocations <= budget,
        "{name}: full walk of {steps} keys made {} allocations, budget {budget} \
         ({MAX_ALLOCS_PER_STEP}/step); stats: {stats:?}",
        stats.allocations
    );
    eprintln!(
        "{name}: {steps} steps, {} allocations ({:.2}/step), {} bytes allocated",
        stats.allocations,
        stats.allocations as f64 / steps as f64,
        stats.bytes_allocated
    );
}

#[test]
fn set_walk_allocates_per_step_not_per_table() {
    assert_walk_allocates_per_step("alloc_walk_set", TableType::Set, false);
}

#[test]
fn read_concurrency_set_walk_allocates_per_step_not_per_table() {
    assert_walk_allocates_per_step("alloc_walk_set_rwc", TableType::Set, true);
}

#[test]
fn ordered_set_walk_allocates_per_step_not_per_table() {
    assert_walk_allocates_per_step("alloc_walk_oset", TableType::OrderedSet, false);
}
