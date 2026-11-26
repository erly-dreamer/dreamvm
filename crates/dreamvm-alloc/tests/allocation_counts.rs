//! Per-thread diagnostics must cover both installed-provider entry paths.
#![cfg(feature = "count-allocations")]
#![forbid(unsafe_code)]

use allocator_api2::vec::Vec as AllocatorVec;
use dreamvm_alloc::{
    AllocationCategory, Allocator, VmAccounting, capture_allocator, thread_allocations,
};

#[global_allocator]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::system();

#[test]
fn counter_observes_global_and_direct_allocation_and_resize() {
    let observation = ALLOCATOR.observe_global().unwrap();
    let before = thread_allocations();
    let global = std::hint::black_box(vec![5_u8; 1024]);
    assert_eq!(thread_allocations() - before, 1);
    drop(global);

    let accounting = VmAccounting::new();
    accounting.certify_complete_contexts(observation);
    let mut direct = accounting
        .context(AllocationCategory::Processes)
        .with_scope(|| AllocatorVec::<u8, _>::new_in(capture_allocator()));
    let before = thread_allocations();
    direct.try_reserve_exact(1024).unwrap();
    assert_eq!(thread_allocations() - before, 1);
    assert_eq!(
        accounting.snapshot().unwrap().processes,
        direct.capacity(),
        "the buffer's capacity is charged, so the direct provider served it"
    );
    assert!(direct.capacity() >= 1024);
    direct.resize(1024, 17);
    let before = thread_allocations();
    direct.try_reserve_exact(4096).unwrap();
    assert_eq!(thread_allocations() - before, 1);
    assert_eq!(
        accounting.snapshot().unwrap().processes,
        direct.capacity(),
        "the resized capacity stays charged to the captured origin"
    );
    assert!(direct.capacity() >= 4096);
    assert!(direct.iter().all(|&byte| byte == 17));
    let before = thread_allocations();
    drop(direct);
    assert_eq!(thread_allocations(), before);
    assert_eq!(accounting.snapshot().unwrap().total, 0);
}
