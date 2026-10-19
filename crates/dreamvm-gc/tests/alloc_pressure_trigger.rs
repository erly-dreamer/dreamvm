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
//! regression in the cap/flag plumbing is caught without the full VM stack.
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
/// The reserved guard is the pinned reference's four words
/// (`STACK_HEAP_RESERVED_WORDS`).
#[test]
fn heap_need_checks_fit_exactly_and_carry_a_shortfall_once() {
    arm_alloc_pressure_cap(9, 0);
    assert!(
        request_young_capacity(5),
        "five words plus the four-word guard fit exactly"
    );
    assert!(!young_alloc_pressure());
    assert_eq!(
        take_young_capacity_request().map(|request| request.reserved_words()),
        None
    );

    assert!(
        !request_young_capacity(6),
        "one word past the cap must request collection"
    );
    assert!(young_alloc_pressure());
    assert_eq!(
        take_young_capacity_request().map(|request| request.reserved_words()),
        Some(10)
    );
    assert_eq!(
        take_young_capacity_request().map(|request| request.reserved_words()),
        None,
        "the scheduler consumes one reservation once"
    );
    clear_alloc_pressure_cap();
}

/// Y-stack words consume the same logical block as heap words even though
/// DREAM stores them separately. The pinned reference's four guard words
/// remain reserved as well.
#[test]
fn heap_need_checks_include_the_logical_stack() {
    arm_alloc_pressure_cap(12, 2);
    set_stack_words(3);
    assert!(
        request_young_capacity(3),
        "2 heap + 3 stack + 3 need + 4 guard"
    );
    assert!(
        !request_young_capacity(4),
        "the next heap word must collect"
    );
    assert_eq!(
        take_young_capacity_request().map(|request| request.reserved_words()),
        Some(11)
    );
    clear_alloc_pressure_cap();
}
