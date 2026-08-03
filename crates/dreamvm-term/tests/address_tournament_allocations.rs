//! Allocation regression for the timed RA-1 address operation.

#![cfg(feature = "term-address-tournament")]

use std::alloc::System;
use std::hint::black_box;

use dreamvm_term::address_tournament::AddressTournament;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn common_graph_folds_do_not_allocate() {
    let tournament = AddressTournament::common_graph();
    let region = Region::new(GLOBAL);
    black_box(black_box(&tournament).tagged_pointer_fold());
    black_box(black_box(&tournament).relative_offset_fold());
    black_box(black_box(&tournament).hybrid_fold());
    let stats = region.change();

    assert_eq!(stats.allocations, 0);
    assert_eq!(stats.reallocations, 0);
    assert_eq!(stats.deallocations, 0);
}
