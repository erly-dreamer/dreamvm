//! K3 allocation-pressure GC trigger -- the mid-slot heap-overflow trip.
//!
//! # What this guards
//!
//! C BEAM runs `erts_garbage_collect` immediately when a heap allocation would
//! overflow the young generation (`test_heap`/`HAlloc`, driven by
//! `beam_common.c`'s heap-need check against `HEAP_LIMIT(p)`), not only at the
//! reduction-yield point. DREAM's slot-boundary GC alone leaves a process that
//! allocates a large list/binary *within one slot* growing its young region
//! unbounded until the slot yields on the reduction budget (~4000 reductions ==
//! thousands of cons cells, ~17x the 233-word young default).
//!
//! The K3 trigger arms a per-slot soft cap at `young_limit` and trips a
//! thread-local pressure flag once in-slot physical-word allocation reaches it; the
//! interpreter's reduction-boundary check polls the flag and forces an early
//! yield, so the scheduler's slot-boundary GC fires immediately and bounds the
//! young gen mid-slot.
//!
//! # Why this lives at the unit level too
//!
//! The full behavioural path (a real `.beam` building a list, observing the
//! mid-slot GC via `process_info(minor_gcs)`) is covered by
//! `dreamvm-sched/tests/alloc_pressure_oracle.rs` against a committed fixture.
//! This file pins the *mechanism* directly through the public trigger API so a
//! regression in the cap/flag plumbing is caught without the full VM stack, and
//! The inverse-gated snapshot-specific assertion remains available under
//! `--no-default-features`.
//!
//! # OTP citation
//!
//! `erts/emulator/beam/erl_gc.c::erts_garbage_collect` (the GC-on-overflow
//! entry) + `erts/emulator/beam/beam_common.c` `test_heap` need-check.

use dreamvm_gc::{
    arm_alloc_pressure_cap, clear_alloc_pressure_cap, request_young_capacity, set_stack_words,
    take_young_capacity_request, young_alloc_pressure,
};

/// The flag starts low and the cap arms cleanly: arming resets the count and
/// clears any stale pressure. Holds under both feature legs (no allocation
/// involved -- pure trigger-state plumbing).
#[test]
fn arming_the_cap_clears_pressure() {
    arm_alloc_pressure_cap(8, 0);
    assert!(
        !young_alloc_pressure(),
        "a freshly armed cap must start with no pressure"
    );
    clear_alloc_pressure_cap();
    assert!(
        !young_alloc_pressure(),
        "clearing the cap (context-OUT) must leave no pressure"
    );
}

/// BEAM heap checks allow an allocation that ends exactly at the heap limit,
/// but carry an over-limit request to the scheduler before allocation starts.
#[test]
fn heap_need_checks_fit_exactly_and_carry_a_shortfall_once() {
    arm_alloc_pressure_cap(9, 0);
    assert!(
        request_young_capacity(8),
        "eight words plus OTP's guard fit"
    );
    assert!(!young_alloc_pressure());
    assert_eq!(take_young_capacity_request(), None);

    assert!(
        !request_young_capacity(9),
        "one word past the cap must request collection"
    );
    assert!(young_alloc_pressure());
    assert_eq!(take_young_capacity_request(), Some(10));
    assert_eq!(
        take_young_capacity_request(),
        None,
        "the scheduler consumes one reservation once"
    );
    clear_alloc_pressure_cap();
}

/// Y-stack words consume the same logical block as heap words even though
/// DREAM stores them separately. OTP's guard word remains reserved as well.
#[test]
fn heap_need_checks_include_the_logical_stack() {
    arm_alloc_pressure_cap(9, 2);
    set_stack_words(3);
    assert!(
        request_young_capacity(3),
        "2 heap + 3 stack + 3 need + 1 guard"
    );
    assert!(
        !request_young_capacity(4),
        "the next heap word must collect"
    );
    assert_eq!(take_young_capacity_request(), Some(8));
    clear_alloc_pressure_cap();
}

/// Under the snapshot collector (`--no-default-features`), the scheduler seeds
/// the reservation counter from the reference heap's existing occupancy. Cons
/// allocation itself remains outside that reference heap and does not advance
/// the counter between slot boundaries.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn snapshot_collector_reservations_include_existing_occupancy() {
    use dreamvm_term::Term;

    arm_alloc_pressure_cap(9, 4);
    assert!(
        request_young_capacity(4),
        "four occupied plus four requested fits"
    );
    assert!(!young_alloc_pressure());
    assert!(
        !request_young_capacity(5),
        "the snapshot reference must include its four existing entries"
    );
    assert_eq!(take_young_capacity_request(), Some(6));
    arm_alloc_pressure_cap(9, 4);

    // Snapshot cons cells do not advance the physical-word counter. The
    // scheduler re-seeds it from ProcessHeap::young_len at each context-in.
    // Build well past the armed cap. Under the snapshot model these cons cells
    // go through the RAII pool, not the arena, so the cap counter never moves.
    let mut list = Term::nil();
    for n in 0..64_i64 {
        list = Term::cons(Term::from(n), list);
    }
    assert!(
        !young_alloc_pressure(),
        "standalone snapshot cons allocation does not advance the installed count"
    );
    clear_alloc_pressure_cap();
}
