//! Global-allocator cross-check for ADR 0046's B4 evidence ledger.

#![cfg(feature = "unsafe-region-set-storage-tournament")]

use std::alloc::System;
use std::panic::{AssertUnwindSafe, catch_unwind};

use dreamvm_term::{
    RegionSetB4EvidenceInput, RegionSetObservedStartShape, RegionSetStorageCandidate,
    RegionSetStorageGeometry, VmIdentityDomain, VmIdentityRuntimeOwner, execution_word_proof,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[test]
fn b4_ledger_matches_allocator_and_observer_unwind_retires_owner() {
    let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
    let proof = execution_word_proof();
    let young_words = [proof.object_word(11), proof.object_word(22)];
    let young_starts = [
        RegionSetObservedStartShape::Boxed,
        RegionSetObservedStartShape::NotStart,
    ];
    let old_words = [proof.object_word(33)];
    let old_starts = [RegionSetObservedStartShape::Cons];
    let geometry = RegionSetStorageGeometry {
        young_len: 2,
        young_capacity: 5,
        old_len: 1,
        old_capacity: 3,
        cold_len: 2,
        cold_capacity: 4,
    };
    let plan = proof
        .plan_region_set_storage(RegionSetStorageCandidate::UnifiedBoxedCore, geometry)
        .unwrap();

    let region = Region::new(GLOBAL);
    let run = proof
        .with_region_set_b4_evidence(
            &lease,
            RegionSetB4EvidenceInput {
                geometry,
                young_words: &young_words,
                young_starts: &young_starts,
                old_words: &old_words,
                old_starts: &old_starts,
            },
            None,
            |mut storage| {
                assert_eq!(storage.geometry(), Ok(geometry));
            },
        )
        .unwrap();
    let ledger = run.allocator;
    let observed = region.change();

    assert!(ledger.is_fully_retired());
    assert_eq!(ledger.allocation_calls, 2);
    assert_eq!(ledger.deallocation_calls, 2);
    assert_eq!(ledger.requested_bytes_allocated, plan.total_requested_bytes);
    assert_eq!(
        ledger.requested_bytes_deallocated,
        plan.total_requested_bytes
    );
    assert_eq!(observed.allocations, ledger.allocation_calls);
    assert_eq!(observed.deallocations, ledger.deallocation_calls);
    assert_eq!(observed.reallocations, 0);
    assert_eq!(observed.bytes_allocated, ledger.requested_bytes_allocated);
    assert_eq!(
        observed.bytes_deallocated,
        ledger.requested_bytes_deallocated
    );

    // Both observers report only calls and `Layout::size()` requested bytes.
    // Neither value claims allocator headers, usable bytes, reserved virtual
    // memory, or RSS.
    assert_eq!(ledger.allocator_usable_bytes, None);
    assert_eq!(ledger.allocator_reserved_bytes, None);

    let unwind_region = Region::new(GLOBAL);
    let unwind = catch_unwind(AssertUnwindSafe(|| {
        let _ = proof.with_region_set_b4_evidence(
            &lease,
            RegionSetB4EvidenceInput {
                geometry,
                young_words: &young_words,
                young_starts: &young_starts,
                old_words: &old_words,
                old_starts: &old_starts,
            },
            None,
            |mut storage| {
                assert_eq!(storage.geometry(), Ok(geometry));
                panic!("observer unwind");
            },
        );
    }));
    assert!(unwind.is_err());
    drop(unwind);
    let unwind_observed = unwind_region.change();
    assert!(unwind_observed.allocations >= 2);
    assert!(unwind_observed.deallocations >= 2);
    assert!(unwind_observed.bytes_allocated >= plan.total_requested_bytes);
    assert!(unwind_observed.bytes_deallocated >= plan.total_requested_bytes);
}
