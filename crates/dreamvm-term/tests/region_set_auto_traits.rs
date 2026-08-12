//! Positive auto-trait proof for the canonical RegionSet storage owner.

#![cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]

use core::mem::{align_of, needs_drop, size_of};

use dreamvm_term::RegionSetOwner;

fn assert_send<T: Send>() {}

#[test]
fn region_set_owner_is_move_only_send_storage() {
    assert_send::<RegionSetOwner>();
    assert_eq!(size_of::<RegionSetOwner>(), 8);
    assert_eq!(align_of::<RegionSetOwner>(), 8);
    assert!(needs_drop::<RegionSetOwner>());
}

#[test]
fn region_set_owner_has_one_narrow_auto_trait_certification() {
    let source = include_str!("../src/execution_word/region_set/storage.rs");
    let unsafe_impls = source
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("unsafe impl"))
        .collect::<Vec<_>>();

    assert_eq!(unsafe_impls, ["unsafe impl Send for RegionSetOwner {}"]);
}
