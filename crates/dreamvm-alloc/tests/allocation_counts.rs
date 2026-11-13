//! Per-thread diagnostics must cover both installed-provider entry paths.
#![cfg(feature = "count-allocations")]
#![forbid(unsafe_code)]

use allocator_api2::vec::Vec as AllocatorVec;
use dreamvm_alloc::{Allocator, capture_allocator, thread_allocations};

#[global_allocator]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::system();

#[test]
fn counter_observes_global_and_direct_allocation_and_resize() {
    let _observation = ALLOCATOR.observe_global().unwrap();
    let before = thread_allocations();
    let global = std::hint::black_box(vec![5_u8; 1024]);
    assert_eq!(thread_allocations() - before, 1);
    drop(global);

    let mut direct = AllocatorVec::<u8, _>::new_in(capture_allocator());
    let before = thread_allocations();
    direct.try_reserve_exact(1024).unwrap();
    assert_eq!(thread_allocations() - before, 1);
    direct.resize(1024, 17);
    let before = thread_allocations();
    direct.try_reserve_exact(4096).unwrap();
    assert_eq!(thread_allocations() - before, 1);
    assert!(direct.iter().all(|&byte| byte == 17));
    let before = thread_allocations();
    drop(direct);
    assert_eq!(thread_allocations(), before);
}
