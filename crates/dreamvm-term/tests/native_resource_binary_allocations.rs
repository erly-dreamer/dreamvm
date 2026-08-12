//! Allocation and ownership accounting for the cold resource-binary path.

use std::alloc::System;
use std::any::{Any, TypeId};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_term::{
    NativeResourceAllocationLease, NativeResourceAllocationManifest, NativeResourceBinaryLease,
    Ref, Term,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

// These are the pinned toolchain's allocator `Layout::size()` requests. They
// exclude allocator metadata, usable-size rounding, and the preexisting native
// allocation or ordinary payload.
//
// The wrapper carries a discriminant word since the cold retained storage
// gained a third shape (a binary accumulator's allocation) alongside the
// native lease and the unaligned repack. Two shapes fitted a niche; three do
// not. The eight bytes buy `binary:referenced_byte_size/1` parity for an
// accumulator on both sides of a copy, and land on the cold path only.
// The migration-only PinnedWritable root widens the retained storage payload,
// so its Arc request is 80 bytes while the ordinary request remains 72.
const LEASE_REQUESTED_BYTES: usize = 56;
#[cfg(not(feature = "term-heap-kernel-migration"))]
const RETAINED_WRAPPER_REQUESTED_BYTES: usize = 72;
#[cfg(feature = "term-heap-kernel-migration")]
const RETAINED_WRAPPER_REQUESTED_BYTES: usize = 80;

struct Allocation {
    bytes: Vec<u8>,
    reference: Ref,
    drops: Arc<AtomicUsize>,
}

impl NativeResourceAllocationManifest for Allocation {
    fn reference(&self) -> &Ref {
        &self.reference
    }

    fn value_type_id(&self) -> TypeId {
        TypeId::of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn reference() -> Ref {
    Ref::external(
        erly_symbols::Ref::new(erly_symbols::Atom::known("nonode@nohost"), 0, &[311, 0, 0])
            .expect("test native resource reference"),
    )
}

#[test]
fn cold_wrapper_has_exact_requested_bytes_and_one_allocation_edge() {
    let drops = Arc::new(AtomicUsize::new(0));
    let allocation = NativeResourceAllocationLease::from_manifest(Arc::new(Allocation {
        bytes: vec![0x5a; 1_024],
        reference: reference(),
        drops: Arc::clone(&drops),
    }));
    let weak = allocation.downgrade();

    let lease_region = Region::new(GLOBAL);
    let lease = NativeResourceBinaryLease::from_selector(allocation, |manifest| {
        &manifest
            .as_any()
            .downcast_ref::<Allocation>()
            .expect("test native allocation")
            .bytes
    });
    let lease_stats = lease_region.change();
    assert_eq!(lease_stats.allocations, 1);
    assert_eq!(lease_stats.reallocations, 0);
    assert_eq!(lease_stats.bytes_allocated, LEASE_REQUESTED_BYTES);
    assert_eq!(lease.allocation_strong_count(), 1);

    let ordinary_payload: Arc<[u8]> = Arc::from(vec![0x5a; 1_024]);
    let ordinary_region = Region::new(GLOBAL);
    let ordinary = Term::bitstring(Arc::clone(&ordinary_payload), 0, 1_024 * 8);
    let ordinary_stats = ordinary_region.change();

    let native_region = Region::new(GLOBAL);
    let native = Term::native_resource_binary(lease.clone());
    let native_stats = native_region.change();

    assert_eq!(ordinary_stats.allocations, 1);
    assert_eq!(native_stats.allocations, ordinary_stats.allocations + 1);
    assert_eq!(ordinary_stats.reallocations, 0);
    assert_eq!(native_stats.reallocations, 0);
    assert_eq!(
        native_stats.bytes_allocated - ordinary_stats.bytes_allocated,
        RETAINED_WRAPPER_REQUESTED_BYTES
    );
    assert_eq!(lease.allocation_strong_count(), 1);

    let aligned = native.binary_subrange(7, 65).expect("large aligned view");
    let repacked = native
        .bitstring_subrange(1, 200 * 8)
        .expect("large unaligned repack");
    let small = native.binary_subrange(0, 64).expect("small copied view");
    let native_lease = native.native_resource_binary_lease().unwrap();
    for retained in [&aligned, &repacked] {
        let retained_lease = retained.native_resource_binary_lease().unwrap();
        assert!(retained_lease.same_binary_lease(native_lease));
        assert_eq!(retained_lease.allocation_strong_count(), 1);
    }
    assert!(small.native_resource_binary_lease().is_none());

    drop(lease);
    drop(native);
    drop(aligned);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert!(weak.upgrade().is_some());
    drop(repacked);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert!(weak.upgrade().is_none());
    drop(small);
    drop(ordinary);
}
