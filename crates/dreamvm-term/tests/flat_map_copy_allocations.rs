//! Allocation regression for structural copying of flat maps.

#![cfg(feature = "unsafe-arena")]

use std::alloc::System;

use dreamvm_term::{Arena, ReprView, Term};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn flat_map_copy_allocates_only_the_pair_vector_and_outer_box() {
    let source = Term::map_from_pairs(
        (0..4)
            .map(|key| (Term::int(key), Term::int(key * 10)))
            .collect(),
    );
    let mut destination = Arena::off_heap();

    // Warm thread-local copy state before measuring the structural copy.
    let _ = source.copy_into(&mut destination);

    let region = Region::new(GLOBAL);
    let copied = source.copy_into(&mut destination);
    let stats = region.change();

    assert_eq!(copied, source);
    assert!(matches!(copied.view(), ReprView::Map(_)));
    assert_eq!(
        stats.allocations, 2,
        "flat-map copy must allocate only its pair vector and outer box"
    );
}
