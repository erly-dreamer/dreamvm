//! Allocation regression for heterogeneous higher-order BIF GC roots.

use std::alloc::System;

use dreamvm_error::{ApplyFunContinuation, MergeSortState, SortPost};
use dreamvm_term::Term;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn heterogeneous_apply_fun_root_visiting_does_not_allocate() {
    let mut continuation = ApplyFunContinuation::ListsSort {
        state: MergeSortState {
            src: vec![Term::int(1), Term::int(2)],
            buf: vec![Term::int(3), Term::int(4)],
            n: 2,
            width: 1,
            i: 0,
            left: 0,
            mid: 1,
            right: 2,
            ai: 0,
            bi: 1,
            di: 0,
        },
        fun_term: Term::int(5),
        post: SortPost::MapsIterator { map: Term::int(6) },
    };

    let region = Region::new(GLOBAL);
    let mut roots = 0;
    continuation.visit_term_roots_mut(|_| roots += 1);
    let stats = region.change();

    assert_eq!(roots, 6);
    assert_eq!(stats.allocations + stats.reallocations, 0);
}
