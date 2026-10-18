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

/// Wait for allocator traffic from threads that are still winding down.
///
/// Dropping a VM joins its runtime threads, but a joined thread can still run
/// its thread-local destructors after the join returns. Those frees belong to
/// the lifetime being measured (or the warm-up before it) and land on whichever
/// side of a `Region` boundary the scheduler happens to put them. Counters are
/// settled only when they stop moving, so a real leak still shows as a
/// permanent imbalance.
fn settle_allocator() {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut quiet = 0;
    let mut last = GLOBAL.stats();
    while quiet < 20 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
        let now = GLOBAL.stats();
        if now == last {
            quiet += 1;
        } else {
            quiet = 0;
            last = now;
        }
    }
}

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

#[cfg(feature = "test-observability")]
mod collection_phases {
    use super::*;
    use dreamvm_term::collection_allocation_observation::{
        CollectionAllocationPhase, CollectionAllocationSnapshot,
    };
    // Fixed storage ensures observing allocator totals does not allocate.
    static PHASES: std::sync::Mutex<
        [Option<(CollectionAllocationSnapshot, stats_alloc::Stats)>; 5],
    > = std::sync::Mutex::new([None; 5]);
    pub fn record(snapshot: CollectionAllocationSnapshot) {
        if snapshot.kind != dreamvm_term::RegionSetCollectionKind::Full {
            return;
        }
        let index = match snapshot.phase {
            CollectionAllocationPhase::Begin => 0,
            CollectionAllocationPhase::Prepared => 1,
            CollectionAllocationPhase::Committed => 2,
            CollectionAllocationPhase::Retired => 3,
            CollectionAllocationPhase::Settled => 4,
        };
        let stats = GLOBAL.stats();
        let mut phases = PHASES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if index == 0 {
            *phases = [None; 5];
        }
        phases[index] = Some((snapshot, stats));
    }
    pub fn take() -> [Option<(CollectionAllocationSnapshot, stats_alloc::Stats)>; 5] {
        std::mem::take(
            &mut *PHASES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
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
    settle_allocator();

    #[cfg(feature = "test-observability")]
    let allocation_baseline = GLOBAL.stats();
    #[cfg(feature = "test-observability")]
    let _phase_observer =
        dreamvm_term::collection_allocation_observation::observe_collection_allocations(
            collection_phases::record,
        )
        .unwrap_or_else(|_| panic!("the isolated lifetime test owns its collection observer"));
    let region = Region::new(GLOBAL);
    let fixture = WritableBinary::new();
    assert_eq!(portable(fixture.run(0)), Term::Binary(Vec::new()));
    assert_eq!(portable(fixture.run(1)), Term::Binary(vec![0]));
    assert_eq!(portable(fixture.run(8)), Term::Binary((0..8).collect()));
    let output = fixture.run_collected(OUTPUT_SIZE);
    #[cfg(feature = "test-observability")]
    {
        let phases = collection_phases::take()
            .map(|phase| phase.expect("the real full collection exposes each owning phase"));
        let [
            (begin, _before),
            (prepared, at_prepare),
            (committed, at_commit),
            (retired, at_retire),
            (settled, at_settle),
        ] = phases;
        assert_eq!(begin.candidate_bytes, 0);
        assert_eq!(prepared.source_bytes, begin.source_bytes);
        assert_eq!(prepared.source_bytes, committed.source_bytes);
        assert_eq!(prepared.candidate_bytes, committed.candidate_bytes);
        assert_eq!(retired.source_bytes, 0);
        assert_eq!(settled.source_bytes, 0);
        assert_eq!(retired.candidate_bytes, prepared.candidate_bytes);
        assert_eq!(settled.candidate_bytes, prepared.candidate_bytes);
        // Gross requests cover all intervening tracing/forwarding/HashSet and
        // temporary candidate scratch, even if freed before the next sample.
        // Use gross requests since fresh lifetime admission, not net bytes at
        // Begin: a shrinking realloc can transiently overlap both allocations
        // without adding positive realloc bytes. Prior gross requests cover it.
        // Carry-in outside this fresh lifetime is excluded, not inferred zero.
        let requested_upper = (at_settle - allocation_baseline)
            .bytes_allocated
            .checked_mul(2)
            .unwrap();
        let b5_overlap = prepared
            .source_bytes
            .checked_add(prepared.candidate_bytes)
            .unwrap();
        assert!(requested_upper >= b5_overlap);
        for (label, stats) in [
            ("prepared", at_prepare),
            ("committed", at_commit),
            ("retired", at_retire),
            ("settled", at_settle),
        ] {
            let stage = stats - allocation_baseline;
            let retained = stage
                .bytes_allocated
                .checked_sub(stage.bytes_deallocated)
                .expect("scope-born phase retention is conserved");
            eprintln!("fullGC {label}: scope-born retained requested bytes={retained}");
        }
        eprintln!(
            "fullGC exact B5 overlap={b5_overlap}; postretirement B5 backing={}; scope-born requested-byte upper including scratch={requested_upper}; external carry-in/shared backing excluded",
            retired.candidate_bytes
        );
        // Full collection's minimum capacity can limit shrink. Record actual
        // backing after retirement rather than asserting an invented ratio.
    }
    drop(fixture);
    settle_allocator();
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
    settle_allocator();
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
