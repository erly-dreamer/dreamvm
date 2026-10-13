//! Allocator handles in an executable whose global allocator is not the
//! observing `Allocator`.

use allocator_api2::vec::Vec;
use dreamvm_alloc::{
    AccountingError, AllocationCategory, Allocator, VmAccounting, capture_allocator,
};
use std::alloc::System;

static NOT_INSTALLED: Allocator<System> = Allocator::system();

#[test]
fn an_allocator_that_is_not_installed_cannot_be_confirmed() {
    assert_eq!(
        NOT_INSTALLED.observe_global().err(),
        Some(AccountingError::GlobalObservationUnavailable)
    );
    let accounting = VmAccounting::new();
    assert_eq!(
        accounting.snapshot(),
        Err(AccountingError::IncompleteContexts)
    );
}

#[test]
fn handles_work_as_ordinary_allocators() {
    let accounting = VmAccounting::new();
    let mut values = accounting
        .context(AllocationCategory::Processes)
        .with_scope(|| Vec::new_in(capture_allocator()));
    values.try_reserve_exact(3).unwrap();
    values.extend_from_slice(&[11_u64, 22, 33]);
    values.try_reserve_exact(31).unwrap();
    assert_eq!(values.as_slice(), &[11, 22, 33]);
    let boxed = values.into_boxed_slice();
    assert_eq!(&*boxed, &[11, 22, 33]);
}
