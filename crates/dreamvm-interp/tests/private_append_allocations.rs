//! Owner-lifetime allocation conservation for real private-append bytecode.

use std::alloc::System;

#[path = "support/portable_terms.rs"]
mod portable_terms;
use dreamvm_term::OwnedTerm;
use dreamvm_test_harness::Harness;
use erly_etf::Term;
use portable_terms::{integer, portable, small_integer};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

struct WritableBinary {
    harness: Harness,
}

impl WritableBinary {
    fn new() -> Self {
        let mut harness = Harness::new();
        harness
            .load_fixture("writable_binary")
            .expect("writable binary fixture loads");
        Self { harness }
    }

    fn run_collected(&self, count: i64) -> OwnedTerm {
        self.harness
            .call("writable_binary", "build_collect", &[integer(count)])
            .result
            .expect("writable_binary:build_collect/1")
    }

    fn run(&self, count: i64) -> OwnedTerm {
        self.harness
            .call("writable_binary", "build", &[integer(count)])
            .result
            .expect("writable_binary:build/1")
    }
}

#[test]
fn private_append_retires_vm_and_detached_result_allocations() {
    const OUTPUT_SIZE: i64 = 4096;
    let expected: Vec<u8> = (0..OUTPUT_SIZE).map(|index| (index % 256) as u8).collect();
    // Warm the identical complete owner lifetime, including result projection,
    // so one-time atom and runtime initialization precede the measurement.
    {
        let warm = WritableBinary::new();
        for count in [0, 1, 8] {
            drop(portable(warm.run(count)));
        }
        let warm_output = warm.run_collected(OUTPUT_SIZE);
        drop(warm);
        drop(portable(warm_output));
    }

    let region = Region::new(GLOBAL);
    let fixture = WritableBinary::new();
    assert_eq!(portable(fixture.run(0)), Term::Binary(Vec::new()));
    assert_eq!(portable(fixture.run(1)), Term::Binary(vec![0]));
    assert_eq!(portable(fixture.run(8)), Term::Binary((0..8).collect()));
    let output = fixture.run_collected(OUTPUT_SIZE);
    drop(fixture);
    // Entry and VM owners are gone, but detached output remains readable.
    let retained = region.change();
    assert!(
        retained.allocations > retained.deallocations,
        "detached binary output must retain an allocation after VM death"
    );
    assert!(
        retained.bytes_allocated > retained.bytes_deallocated,
        "detached binary output must retain backing bytes after VM death"
    );
    {
        let Term::Tuple(ref parts) = portable(output) else {
            panic!("writable_binary:build_collect/1 returns its collection counters and binary");
        };
        let [before, after, Term::Binary(actual)] = parts.as_slice() else {
            panic!("collection result has two counters and the retained binary");
        };
        assert!(
            small_integer(after).expect("collection count fits the bounded fixture")
                > small_integer(before).expect("collection count fits the bounded fixture"),
            "the explicit major collection increments canonical collection accounting"
        );
        assert_eq!(actual, &expected);
    }
    let final_stats = region.change();
    let requested_byte_upper_bound = final_stats
        .bytes_allocated
        .checked_mul(2)
        .expect("the bounded fixture's requested-byte envelope fits usize");
    // stats_alloc counts positive realloc size deltas. Doubling all scope-born
    // requested bytes also covers simultaneous old/new realloc backing. This
    // is a conservative upper bound, not an exact peak or an RSS observation.
    assert_eq!(
        final_stats.allocations, final_stats.deallocations,
        "VM and detached result death conserve scope-born allocation owners"
    );
    assert_eq!(
        final_stats.bytes_allocated, final_stats.bytes_deallocated,
        "VM and detached result death conserve scope-born requested bytes"
    );
    eprintln!(
        "after VM death: retained allocations={}, retained bytes={}; \
        scope-born requested-byte upper bound={requested_byte_upper_bound}; \
        after detached result death: net allocations=0, net bytes=0",
        retained.allocations - retained.deallocations,
        retained.bytes_allocated - retained.bytes_deallocated
    );
}
