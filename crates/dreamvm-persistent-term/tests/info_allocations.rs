//! Allocation regression for `persistent_term:info/0` term accounting.

use std::alloc::System;

use dreamvm_persistent_term::PersistentTermTable;
use dreamvm_term::Term;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn info_does_not_allocate_for_immediate_keys_and_values() {
    const ENTRIES: usize = 4;

    let table = PersistentTermTable::new();
    for key in 0..ENTRIES {
        table.put(Term::int(key as i64), Term::int((key * 10) as i64));
    }

    let region = Region::new(GLOBAL);
    let (count, memory) = table.info();
    let stats = region.change();

    assert_eq!(count, ENTRIES);
    assert!(memory > 0);
    assert_eq!(
        stats.allocations, 0,
        "immediate term accounting must stay within the inline worklist"
    );
}
