//! Verify allocator handles against an executable with an unwrapped Global.
#![cfg(feature = "origin-handles-qualification")]

use allocator_api2::vec::Vec;
use dreamvm_alloc::{Allocator, GlobalObservation, OriginAccount, capture_allocator};
use std::alloc::System;

static UNINSTALLED: Allocator<System> = Allocator::system();

#[test]
fn an_unwrapped_global_never_certifies_or_charges_owned_handles() {
    assert!(GlobalObservation::probe().is_err());
    assert!(UNINSTALLED.observe_global().is_err());

    let original = OriginAccount::new();
    let mut values = original.origin().with_scope(|| {
        let mut values = Vec::new_in(capture_allocator());
        values.try_reserve_exact(3).unwrap();
        values.extend_from_slice(&[11_u64, 22, 33]);
        values
    });
    let other = OriginAccount::new();
    other.origin().with_scope(|| {
        values.try_reserve_exact(31).unwrap();
        assert_eq!(values.as_slice(), &[11, 22, 33]);
        drop(values.into_boxed_slice());
    });
    assert_eq!(original.snapshot().live_bytes, 0);
    assert_eq!(other.snapshot().live_bytes, 0);
}
