//! Allocation regression for `persistent_term:get/0` pair construction.

use std::alloc::System;
use std::sync::Arc;

use dreamvm_error::NativeOutcome;
use dreamvm_persistent_term::{PersistentTermTable, dispatch};
use dreamvm_term::Term;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn get_all_allocates_only_the_snapshot_list_and_tuple_boxes() {
    const ENTRIES: usize = 4;

    let table = Arc::new(PersistentTermTable::new());
    for key in 0..ENTRIES {
        table.put(Term::int(key as i64), Term::int((key * 10) as i64));
    }

    // Warm thread-local arena state before measuring the complete BIF path.
    let empty = Arc::new(PersistentTermTable::new());
    let _ = dispatch::dispatch("persistent_term", "get", 0, &[], &empty);

    let region = Region::new(GLOBAL);
    let result =
        dispatch::dispatch("persistent_term", "get", 0, &[], &table).expect("get/0 is handled");
    let stats = region.change();

    assert_eq!(result.reductions, ENTRIES as u32);
    assert!(matches!(result.outcome, NativeOutcome::Return(_)));
    assert_eq!(
        stats.allocations,
        1 + ENTRIES * 2,
        "get/0 needs one snapshot vector plus one tuple box and cons per entry"
    );
}
