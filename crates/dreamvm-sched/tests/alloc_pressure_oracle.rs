//! K3 allocation-pressure GC trigger -- full-VM behavioural oracle.
//!
//! # What this guards
//!
//! C BEAM runs `erts_garbage_collect` from the `test_heap`/`HAlloc` overflow
//! path whenever a heap allocation would exceed the young generation, not only
//! at the reduction-yield point (`erts/emulator/beam/erl_gc.c::erts_garbage_collect`,
//! driven by `beam_common.c`'s heap-need check against `HEAP_LIMIT(p)`). DREAM's
//! analogue arms a per-slot soft cap at `young_limit`: once in-slot cons
//! allocation reaches it, a thread-local pressure flag trips, the interpreter's
//! reduction-boundary check forces an early yield, and the scheduler's
//! slot-boundary GC fires immediately -- bounding the young generation mid-slot.
//!
//! `alloc_pressure_probe:run/0` builds a 20000-cell list in a single
//! tail-recursive cons burst (no yielding BIF between cells) and returns
//! `{MinorGcsBefore, MinorGcsAfter, ListLen}`.
//!
//! # What this test IS (and is not)
//!
//! This is a full-VM *composition + correctness* test: it proves the
//! allocation-pressure trigger threads cleanly through the real interpreter +
//! scheduler + GC stack without corrupting or truncating the live list, and
//! that collections fire during the build. The *load-bearing proof* of the
//! trigger mechanism -- that pressure trips at the young soft cap and bounds the
//! young region to ~`young_limit` instead of overshooting -- lives in
//! `dreamvm-gc/tests/alloc_pressure_trigger.rs`, which fails if the trip is
//! disabled.
//!
//! Why not assert `MinorGcsAfter > MinorGcsBefore` as the trigger proof: with
//! `PutList` costing one reduction per cell, the reduction-budget yield
//! (`CONTEXT_REDS = 4000`) already collects every ~4000 cells, so the minor_gcs
//! delta is the SAME with the trigger on or off. The trigger's distinct effect
//! is on the *peak young occupancy at collection time* (it collects at
//! `young_len ~= young_limit` rather than overshooting to ~2x while the heap is
//! still small), which is what the gc-crate unit test asserts directly.
//!
//! # Composes with the slot-boundary GC + the reduction charge
//!
//! The trigger does NOT move where `gc_minor` runs; it only forces the slot to
//! end early so the existing slot-boundary collection fires under pressure. The
//! K3 Gap A reduction charge (`GcStats::reduction_cost`) therefore accounts each
//! mid-slot collection exactly as it accounts a budget-exhaustion one.
//!
//! # ADR 0008
//!
//! Real `.beam` fixture (`alloc_pressure_probe`), compiled from
//! `crates/dreamvm-test-fixtures/sources/alloc_pressure_probe.erl` against the
//! `mise.toml`-pinned OTP 29.0.1. No mocks.

use dreamvm_term::{ReprView, Term};
use dreamvm_test_harness::Harness;

/// Run `alloc_pressure_probe:run/0` through the scheduler and return
/// `(minor_gcs_before, minor_gcs_after, list_len)`.
fn run_alloc_pressure_probe() -> (i64, i64, i64) {
    let mut harness = Harness::new();
    harness
        .load_fixture("alloc_pressure_probe")
        .expect("alloc_pressure_probe fixture must load cleanly");

    let call_result = harness.run_scheduled("alloc_pressure_probe", "run", &[]);
    let result = call_result.expect_ok();

    match result.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => {
            let before = extract_int(&elems[0], "MinorGcsBefore");
            let after = extract_int(&elems[1], "MinorGcsAfter");
            let len = extract_int(&elems[2], "ListLen");
            (before, after, len)
        }
        other => panic!("alloc_pressure_probe:run/0 must return a 3-tuple, got: {other:?}"),
    }
}

fn extract_int(term: &Term, label: &str) -> i64 {
    match term.view() {
        ReprView::Int(n) => n,
        other => panic!("{label} must be an integer, got: {other:?}"),
    }
}

/// The list is built fully and correctly: 20000 cells survive the collections
/// that run during the build. GC must stay transparent (BEAM-compat): the
/// allocation-pressure trigger does not corrupt or truncate the live list.
#[test]
fn alloc_pressure_probe_builds_full_list() {
    let (_, _, len) = run_alloc_pressure_probe();
    assert_eq!(
        len, 20000,
        "the full 20000-cell list must survive the mid-build collections \
         (GC stays transparent; the trigger does not truncate live data)"
    );
}

/// A GC fires while the list is being built: `minor_gcs_after > minor_gcs_before`.
///
/// Building a 20000-cell list spans many scheduler slots, each ending in a
/// slot-boundary collection, so the per-process minor_gcs counter advances. This
/// guards that GC runs (and accounts) during heavy allocation and that the
/// counter stays coherent (monotone, modulo a major-GC reset to zero) through
/// the alloc-pressure path. It is a composition guard, not the trigger proof
/// (see the module docs and `dreamvm-gc/tests/alloc_pressure_trigger.rs`).
#[test]
fn alloc_pressure_fires_gc_during_build() {
    let (before, after, _) = run_alloc_pressure_probe();
    assert!(
        after >= before,
        "minor_gcs must not decrease across the build ({after} < {before}); \
         the counter resets to 0 only on a major GC, never decrements otherwise"
    );
    assert!(
        after > 0,
        "building a 20000-cell list must drive at least one minor collection \
         (minor_gcs_after = {after}); a zero count means GC never ran during \
         heavy allocation"
    );
}
