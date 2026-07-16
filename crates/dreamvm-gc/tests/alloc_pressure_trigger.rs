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
//! so the contract holds under BOTH the default copying collector
//! (`unsafe-arena`) and the `--no-default-features` snapshot collector.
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

/// Under the default copying collector, building cons cells into the running
/// process's young `Region` past the armed soft cap trips the pressure flag
/// mid-slot, and a subsequent collection (which re-arms the cap over the fresh
/// region) drops it back -- the bound C BEAM enforces at `test_heap`/`HAlloc`.
#[cfg(feature = "unsafe-arena")]
#[test]
#[allow(unsafe_code)]
fn alloc_past_the_cap_trips_pressure_then_gc_bounds_it() {
    use dreamvm_gc::{ProcessHeap, Rootset};
    use dreamvm_term::Term;

    // A small cap so the test allocates a handful of cells, not thousands.
    const CAP: usize = 9;

    let mut heap = ProcessHeap::with_capacity(CAP);
    // SAFETY: `heap` outlives the guard, which remains in scope through the
    // collection and drops before the heap.
    let arena = unsafe { heap.install_arena() };
    // Arena context-in arms the cap with this heap's `young_limit`.

    // Build a list one cons at a time into the young region (the in-slot
    // allocation C BEAM would test_heap-check). No pressure until the cap.
    let mut list = Term::nil();
    let mut tripped_at = None;
    for n in 0..(CAP as i64 * 2) {
        list = Term::cons(Term::from(n), list);
        if young_alloc_pressure() && tripped_at.is_none() {
            tripped_at = Some(n as usize + 1);
        }
    }

    let tripped_at = tripped_at.expect("pressure must trip once in-slot cons exceeds the cap");
    let expected_cells = (CAP - dreamvm_gc::STACK_HEAP_RESERVED_WORDS) / 2;
    assert_eq!(
        tripped_at,
        expected_cells + 1,
        "an exact fit is usable; pressure starts with the first allocation past it"
    );

    // The young region grew past the cap mid-slot (this is the unbounded growth
    // the trigger exists to interrupt): the slot would have kept allocating to
    // the reduction budget without it.
    let young_before_gc = heap.young_len();
    assert!(
        young_before_gc >= CAP,
        "young region must hold the in-slot allocations before the bounding GC \
         (held {young_before_gc}, cap {CAP})"
    );

    // The collection that the pressure trip drives: the scheduler runs the
    // slot-boundary GC and re-arms the cap over the fresh young region. Here we
    // run it directly (the `list` is the sole root) and re-arm as the scheduler
    // does after the boundary GC.
    {
        let mut roots = Rootset::with_capacity(1);
        roots.push(&mut list);
        heap.gc_minor_roots(&mut roots, None);
    }
    arm_alloc_pressure_cap(heap.young_limit(), heap.young_len());

    assert!(
        !young_alloc_pressure(),
        "re-arming over the freshly-collected young region must clear pressure"
    );

    // The survivor list is intact after the bounding GC (the trigger does not
    // corrupt the live data -- GC stays transparent, BEAM-compat).
    let mut cur = list;
    let mut count = 0;
    while let Some((_, tl)) = cur.as_cons() {
        count += 1;
        let next = tl.clone();
        cur = next;
    }
    assert_eq!(
        count,
        CAP * 2,
        "every consed element must survive the bounding collection"
    );
    drop(arena);
    clear_alloc_pressure_cap();
}

/// Box allocations consume the same BEAM-word budget as cons cells. A pair of
/// two-element tuples are six physical words and exactly fill the usable part
/// of a seven-word block once OTP's guard word is reserved.
#[cfg(feature = "unsafe-arena")]
#[test]
#[allow(unsafe_code)]
fn boxed_words_participate_in_allocation_pressure() {
    use dreamvm_gc::ProcessHeap;
    use dreamvm_term::Term;

    let mut heap = ProcessHeap::with_capacity(7);
    let arena = unsafe { heap.install_arena() };
    let _first = Term::tuple(vec![Term::from(1), Term::from(2)]);
    assert!(!young_alloc_pressure());
    let _second = Term::tuple(vec![Term::from(3), Term::from(4)]);
    assert!(!young_alloc_pressure(), "an exact fit remains usable");
    assert_eq!(heap.young_len(), 6);
    let _third = Term::tuple(vec![Term::from(5)]);
    assert!(young_alloc_pressure());

    drop(arena);
    clear_alloc_pressure_cap();
}

/// Under the snapshot collector (`--no-default-features`), the scheduler seeds
/// the reservation counter from the reference heap's existing occupancy. Cons
/// allocation itself remains outside that reference heap and does not advance
/// the counter between slot boundaries.
#[cfg(not(feature = "unsafe-arena"))]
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
