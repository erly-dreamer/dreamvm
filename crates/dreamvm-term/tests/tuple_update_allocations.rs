//! Allocation regressions for detached tuple element replacement.

use std::alloc::System;

use dreamvm_term::{OffHeapTerm, ReprView, Term};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn nested_list(depth: usize) -> Term {
    (0..depth).rev().fold(Term::nil(), |tail, value| {
        Term::cons(Term::int(value as i64), tail)
    })
}

#[test]
fn tuple_update_allocations_depend_only_on_outer_root_ownership() {
    let nested = nested_list(256);
    let mut stored = OffHeapTerm::detach(&Term::tuple2(Term::int(1), nested.clone()));

    let region = Region::new(GLOBAL);
    stored
        .set_tuple_element(1, &Term::int(99))
        .expect("position is valid");
    let stats = region.change();

    assert_eq!(stats.allocations, 0);
    assert_eq!(stats.reallocations, 0);
    let ReprView::Tuple(elems) = stored.view() else {
        panic!("updated value must remain a tuple");
    };
    assert_eq!(elems[0], Term::int(99));
    assert_eq!(elems[1], nested);

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    {
        let original = OffHeapTerm::detach(&Term::tuple2(Term::int(1), nested.clone()));
        let mut updated = original.clone();

        let region = Region::new(GLOBAL);
        updated
            .set_tuple_element(1, &Term::int(99))
            .expect("position is valid");
        let stats = region.change();

        assert_eq!(stats.allocations, 1);
        assert_eq!(stats.reallocations, 0);
        assert_eq!(original, Term::tuple2(Term::int(1), nested.clone()));
        assert_eq!(updated, Term::tuple2(Term::int(99), nested));
    }
}
