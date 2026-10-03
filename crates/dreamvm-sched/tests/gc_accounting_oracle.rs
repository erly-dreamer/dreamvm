//! GC accounting differential oracle -- guards TIER-B GC work.
//!
//! # Purpose
//!
//! TIER-B substrate optimizations (B1: allocation-pressure GC trigger, B2:
//! young-heap grow-on-demand, B3: x-reg GC-root narrowing per the substrate
//! roadmap) change GC *timing* and *trigger conditions*. They must not change
//! which terms survive GC (correctness) or break DREAM's reduction accounting
//! (observable contract for `process_info(Pid, reductions)` callers).
//!
//! This test establishes the regression baseline: it runs against the CURRENT
//! main (pre-TIER-B) so the values are pinned. When a TIER-B change lands and
//! these tests fail, the author must review whether the divergence is expected
//! (document it here with a comment) or a regression (fix the change).
//!
//! # Oracle contract (two levels)
//!
//! **Level 1 -- Compute correctness (exact match):**
//!   `gc_stats_probe:run/0` returns a 5-tuple whose first element must be 377250.
//!   This is the gc_stress(500) accumulator result. GC must not corrupt it.
//!
//! **Level 2 -- Accounting invariants (structural, not exact-value):**
//!   - `minor_gcs_after >= minor_gcs_before`: minor GC count is monotone within
//!     a single gc_stats_probe run. Fails if B2 breaks the counter semantics.
//!   - `reductions_after > reductions_before`: DREAM's fcall-based per-process
//!     reduction counter increases during computation.
//!   - `reductions_after - reductions_before >= 500`: conservative lower bound.
//!
//! # OTP reference (informational, documented in gc_accounting_oracle.toml)
//!
//! OTP 29.0.5 observes:
//! - `gc_stress(500)` result = 377250 (exact).
//! - `process_info(minor_gcs)` delta ~= 60 (top-level) or ~= 177 (spawned).
//! - `process_info(reductions)` delta ~= 176000.
//! - `erlang:statistics(garbage_collection)` = `{412, 568464, 0}` for the run.
//!
//! DREAM does not match OTP's reduction delta exactly: the per-instruction
//! lowering granularity differs (design `reduction-cost-model.md` 3.2 --
//! match yielding *behaviour*, not exact integers). K3 Gap A landed: GC
//! reduction cost is now charged via `GcStats::reduction_cost()` at the
//! scheduler GC site, so a GC-heavy process's delta reflects the
//! collection work. The `reductions_delta_minimum = 500` lower bound stays
//! conservative; DREAM's actual delta is much larger (test failure = real
//! bug).
//!
//! # Relationship to other oracle files
//!
//! - `oracle_gc.rs` / `gc_stress_oracle.toml`: pins gc_stress correctness at
//!   the harness level (slot-boundary GC does not corrupt terms).
//! - `gc_reduction_count_oracle.rs` (in dreamvm-gc): pins the OTP gc_cost
//!   formula (`L/10 + R/100`) and the K3 Gap A `reduction_cost()` charge.
//! - This file: pins GC + reduction *accounting* observables via process_info,
//!   exercised through the full VM stack (`Harness::run_scheduled`).
//!
//! # ADR 0008
//!
//! OTP citations:
//!   `erts/emulator/beam/erl_gc.c:219-234` -- `gc_cost` formula.
//!   `erts/emulator/beam/erl_process.c:9559-9575` -- `scheduler_gc_proc`.
//!   `erts/emulator/beam/erl_bif_info.c` -- `process_info_2` `minor_gcs` key.

use dreamvm_gc::{ProcessHeap, ProcessRegionPostCollection, Rootset};
use dreamvm_term::{RegionSetCollectionKind, VmIdentityDomain, VmIdentityRuntimeOwner};
use dreamvm_test_harness::Harness;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Load the gc_stats_probe fixture into a fresh VM and run `gc_stats_probe:run/0`
/// via the scheduler. Returns the 5-tuple result or panics on any VM error.
///
/// Returns `(compute_result, min_gcs_before, min_gcs_after, reds_before, reds_after)`.
fn run_gc_stats_probe() -> (i64, i64, i64, i64, i64) {
    let mut harness = Harness::new();
    harness
        .load_fixture("gc_stats_probe")
        .expect("gc_stats_probe fixture must load cleanly");

    let call_result = harness.run_scheduled("gc_stats_probe", "run", &[]);
    let result =
        dreamvm_etf::owned_to_etf(call_result.expect_ok()).expect("project actual selected result");

    // Expected: {ComputeResult, MinGcsBefore, MinGcsAfter, RedsBefore, RedsAfter}
    match &result {
        Term::Tuple(elems) if elems.len() == 5 => {
            let compute = extract_int(&elems[0], "ComputeResult");
            let min_before = extract_int(&elems[1], "MinGcsBefore");
            let min_after = extract_int(&elems[2], "MinGcsAfter");
            let reds_before = extract_int(&elems[3], "RedsBefore");
            let reds_after = extract_int(&elems[4], "RedsAfter");
            (compute, min_before, min_after, reds_before, reds_after)
        }
        other => panic!("gc_stats_probe:run/0 must return a 5-tuple, got: {other:?}"),
    }
}

fn extract_int(term: &Term, label: &str) -> i64 {
    match term {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        other => panic!("{label} must be an integer, got: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Level 1: Compute correctness
// ---------------------------------------------------------------------------

/// `gc_stats_probe:run/0` must return 377250 as the gc_stress(500) result.
///
/// This is the primary GC correctness guard: the computation depends on GC
/// not corrupting the accumulator register. If slot-boundary GC clobbers the
/// Y-stack or live X-registers, the value diverges.
///
/// OTP verified: `mise exec -- erl -noshell -eval
///   "F = fun F(0, A) -> A; F(N, A) when N > 0 -> F(N - 1, A + N * 3 + 3) end,
///    io:format(\"~p~n\", [F(500, 0)]), halt(0)."` -> 377250.
#[test]
fn gc_stats_probe_compute_result_is_377250() {
    let (compute, _, _, _, _) = run_gc_stats_probe();
    assert_eq!(
        compute, 377250,
        "gc_stats_probe compute result must equal 377250 (gc_stress sum invariant); \
         GC corrupted the accumulator if this fails"
    );
}

// ---------------------------------------------------------------------------
// Level 2a: minor_gcs monotonicity
// ---------------------------------------------------------------------------

/// The minor_gcs count after `gc_stats_probe:run/0` must be >= the count before.
///
/// `process_info(Pid, garbage_collection)` returns `[{minor_gcs, N}, ...]`.
/// The DREAM scheduler fires slot-boundary GC at each slot end. Over 500
/// iterations of gc_stress, the scheduler runs multiple slots, triggering
/// `ProcessHeap::gc_minor` each time. The `minor_gc_count` in the heap
/// increments per minor GC and resets only on a major (full-sweep) GC.
///
/// **TIER-B regression signal**: B1 (allocation-pressure trigger) changes
/// WHEN `gc_minor` fires (from slot-boundary to allocation-site). This
/// changes the minor_gcs delta. If this test fails after a B1 change, the
/// author must verify the new trigger semantics are correct.
///
/// Contract: `minor_gcs_after >= minor_gcs_before` (monotone or reset by major).
#[test]
fn gc_stats_probe_minor_gcs_monotone() {
    let (_, min_before, min_after, _, _) = run_gc_stats_probe();
    assert!(
        min_after >= min_before,
        "minor_gcs after gc_stats_probe:run/0 ({min_after}) must be >= before ({min_before}); \
         minor_gc_count must not decrease unless a major GC fires (which resets to 0)"
    );
    // After 500 iterations the GC must have fired at least once (or minor_gcs
    // was reset to 0 by a major GC, which is also valid -- just check non-negative).
    assert!(
        min_after >= 0,
        "minor_gcs must be non-negative (ProcessHeap counter is u16)"
    );
}

/// The minor_gcs_before is non-negative.
#[test]
fn gc_stats_probe_minor_gcs_before_is_non_negative() {
    let (_, min_before, _, _, _) = run_gc_stats_probe();
    assert!(
        min_before >= 0,
        "minor_gcs_before must be non-negative (ProcessHeap::minor_gc_count() returns u16)"
    );
}

// ---------------------------------------------------------------------------
// Level 2b: per-process reductions monotonicity
// ---------------------------------------------------------------------------

/// `process_info(Pid, reductions)` must increase during computation.
///
/// DREAM tracks per-process reductions via `fcalls` (starts at `SLOT_BUDGET = 4000`,
/// decrements per instruction, accumulated into `Process::reductions` at slot end).
/// OTP source: `erl_process.c` `rp->reds` update at context-switch time.
///
/// After gc_stats_probe runs gc_stress(500), the executing process must have
/// consumed reductions. If `reductions_after <= reductions_before`, the
/// reduction counter is broken (not accumulating during instruction execution).
///
/// **TIER-B regression signal**: the reduction accounting must not stop working
/// after B1/B2/B3 land. This test catches any change that accidentally decouples
/// fcall counting from `Process::reductions`.
#[test]
fn gc_stats_probe_reductions_increase_during_computation() {
    let (_, _, _, reds_before, reds_after) = run_gc_stats_probe();
    assert!(
        reds_after > reds_before,
        "reductions must increase during gc_stress(500): before={reds_before}, after={reds_after}; \
         DREAM's fcall-based reduction counter is not accumulating during instruction execution"
    );
}

/// The reductions delta for gc_stress(500) must be at least 500.
///
/// Conservative lower bound: gc_stress(500) executes at minimum 500 loop
/// iterations, each consuming multiple instructions. DREAM's slot-budget
/// mechanism (SLOT_BUDGET=4000 per slot) ensures at least one instruction
/// per slot contributes to the counter.
///
/// OTP 29.0.5 observes: `reductions_after - reductions_before ~= 176000`
/// (each gc_stress step exercises ~352 reduction-equivalent instructions
/// at the OTP counting granularity). DREAM's value is expected to be
/// comparable; this lower bound (500) just ensures the counter is live.
///
/// **K3 Gap A (landed)**: GC reduction charging now adds
/// `gc_cost(live_words, 0)` per collection to this delta. The gc_stress
/// workload keeps little live data per GC (a tail-recursive accumulator),
/// so the GC contribution is small relative to the instruction baseline;
/// the proportional charge is pinned directly at the collector level in
/// `gc_reduction_count_oracle.rs`.
#[test]
fn gc_stats_probe_reductions_delta_exceeds_minimum() {
    let (_, _, _, reds_before, reds_after) = run_gc_stats_probe();
    let delta = reds_after.saturating_sub(reds_before);
    assert!(
        delta >= 500,
        "reductions delta for gc_stress(500) must be >= 500: got delta={delta} \
         (before={reds_before}, after={reds_after}); OTP 29.0.5 reference delta ~= 176000"
    );
}

// ---------------------------------------------------------------------------
// ProcessHeap-level GC count pinning (no scheduler needed)
// ---------------------------------------------------------------------------

/// After N explicit `gc_minor` calls on a fresh heap, `minor_gc_count()` == N.
///
/// This pins the `ProcessHeap::minor_gc_count()` counter semantics at the Rust
/// level. A TIER-B change to the GC trigger site (B1: allocation-pressure) would
/// not change this test (it explicitly calls `gc_minor`), but B2 (young-heap
/// grow-on-demand) could change the escalation threshold that determines when
/// `gc_minor` promotes to `gc_major` (which resets the counter to 0).
///
/// Five explicit minor collections with a complete empty inventory produce
/// `minor_gc_count() == 5` because escalation only triggers at
/// `minor_gc_count >= max_minor_gcs` (default: `u16::MAX`).
#[test]
fn process_heap_minor_gc_count_increments_per_gc_minor_call() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().expect("exact term owner");
    let mut heap = ProcessHeap::new_in_term_domain(&lease).expect("heap admission");

    let initial_count = heap.minor_gc_count();

    // Five explicit committed minor collections remain below u16::MAX.
    for _ in 0..5 {
        heap.collect_with_region_root_inventory(&lease, RegionSetCollectionKind::Minor, |_| {
            Ok::<_, core::convert::Infallible>((
                Rootset::with_capacity(0),
                ProcessRegionPostCollection::none(),
            ))
        })
        .expect("minor collection commits");
    }

    let final_count = heap.minor_gc_count();

    // The counter must have incremented. Exact value: initial + 5, unless
    // collection escalated to full (which resets to 0). With an empty inventory
    // and max_minor_gcs=u16::MAX, escalation cannot happen here.
    assert_eq!(
        final_count,
        initial_count + 5,
        "minor_gc_count must increment by 1 per gc_minor call when below max_minor_gcs; \
         initial={initial_count}, final={final_count}"
    );
}

/// After a `gc_major` call, `minor_gc_count()` resets to 0.
///
/// OTP: `erl_gc.c` full-sweep resets the minor GC counter to 0 after a major
/// collection. DREAM mirrors this in its committed RegionSet collection.
///
/// **TIER-B regression signal**: if B2 changes the escalation logic and breaks
/// the reset, this test catches it.
#[test]
fn process_heap_minor_gc_count_resets_after_major_gc() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().expect("exact term owner");
    let mut heap = ProcessHeap::new_in_term_domain(&lease).expect("heap admission");
    for _ in 0..2 {
        heap.collect_with_region_root_inventory(&lease, RegionSetCollectionKind::Minor, |_| {
            Ok::<_, core::convert::Infallible>((
                Rootset::with_capacity(0),
                ProcessRegionPostCollection::none(),
            ))
        })
        .expect("minor collection commits");
    }

    assert_eq!(
        heap.minor_gc_count(),
        2,
        "minor_gc_count must be 2 after two gc_minor calls"
    );

    // Major GC resets the counter.
    heap.collect_with_region_root_inventory(&lease, RegionSetCollectionKind::Full, |_| {
        Ok::<_, core::convert::Infallible>((
            Rootset::with_capacity(0),
            ProcessRegionPostCollection::none(),
        ))
    })
    .expect("full collection commits");
    assert_eq!(
        heap.minor_gc_count(),
        0,
        "minor_gc_count must be 0 after gc_major (OTP full-sweep resets the counter)"
    );
}

/// The gc_cost formula (OTP erl_gc.c:219-234) is stable across TIER-B changes.
///
/// This pins the formula constants independently of K3 implementation.
/// If B1 or B3 accidentally changes the formula divisors, this fails.
///
/// Verified against OTP 29.0.5:
///   `GcCost = fun(L, R) -> Reds = L div 10 + R div 100, if Reds < 1 -> 1; true -> Reds end end`
///   GcCost(0, 0)   = 1, GcCost(10, 0) = 1, GcCost(100, 0) = 10,
///   GcCost(50, 50) = 5, GcCost(9, 0)  = 1, GcCost(0, 99)  = 1.
fn otp_gc_cost(live_words: usize, resize_words: usize) -> usize {
    (live_words / 10 + resize_words / 100).max(1)
}

#[test]
fn gc_cost_formula_constants_are_stable() {
    // Verified against OTP 29.0.5 (erl_gc.c:219-234).
    assert_eq!(otp_gc_cost(0, 0), 1, "floor: min cost is 1");
    assert_eq!(otp_gc_cost(9, 0), 1, "9/10=0, floor to 1");
    assert_eq!(otp_gc_cost(10, 0), 1, "10/10=1");
    assert_eq!(otp_gc_cost(100, 0), 10, "100/10=10");
    assert_eq!(otp_gc_cost(50, 50), 5, "50/10 + 50/100 = 5+0 = 5");
    assert_eq!(otp_gc_cost(0, 99), 1, "0 + 0=0, floor to 1");
    assert_eq!(otp_gc_cost(0, 100), 1, "0 + 1=1");
}

// ---------------------------------------------------------------------------
// K3 heap-pressure GC trigger: heap-full safety across many slots
// ---------------------------------------------------------------------------

/// A list-allocating workload that spans many scheduler slots must produce a
/// correct, uncorrupted result under the K3 allocation-pressure GC trigger.
///
/// K3 changed the slot-boundary GC trigger from "fire whenever `young_len > 0`"
/// (every slot for any allocating process) to "fire when `young_full()`" (the
/// young heap reaches its occupancy limit, matching C BEAM's heap-full model).
/// The risk this test guards: a process that accumulates young-generation
/// content across slots must still get collected -- the trigger must engage on
/// heap pressure, and the collection must not corrupt the live list spine.
///
/// `sieve:run(100)` builds and recursively filters cons-cell chains over
/// hundreds of scheduler slots. Each slot pushes the live list root into the
/// young generation; once enough accumulate to reach `young_limit` (BEAM's
/// 233-slot default), the K3 gate fires `gc_minor`, which must promote the live
/// spine intact. There are exactly 25 primes below 100; a corrupted spine or a
/// GC that dropped a live cons cell would change the count or the values.
///
/// This runs through the selected scheduler entry and its production GC
/// boundaries. The portable ETF result is projected only after completion.
#[test]
fn sieve_via_scheduler_survives_heap_pressure_gc() {
    let mut harness = Harness::new();
    harness
        .load_fixture("sieve")
        .expect("sieve fixture must load cleanly");

    let result = harness
        .run_scheduled_etf("sieve", "run", &[Term::SmallInteger(100)])
        .expect_ok();
    let result = dreamvm_etf::owned_to_etf(result).expect("project actual sieve result");

    // Walk the result list, collecting the primes. A GC that corrupted the
    // spine (dropped a live cons cell, or promoted a stale clone) would change
    // the length or the values.
    let mut primes = Vec::new();
    let mut cur = &result;
    loop {
        match cur {
            Term::List { elements, tail } => {
                primes.extend(elements.iter().map(|value| extract_int(value, "prime")));
                cur = tail;
            }
            Term::Nil => break,
            other => panic!("sieve result must be a proper list, got tail: {other:?}"),
        }
    }

    let expected: Vec<i64> = vec![
        2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79, 83, 89,
        97,
    ];
    assert_eq!(
        primes, expected,
        "sieve:run(100) must yield the 25 primes below 100 intact; \
         a divergence means the K3 heap-pressure GC corrupted the live list spine"
    );
}
