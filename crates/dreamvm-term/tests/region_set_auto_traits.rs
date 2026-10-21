//! Positive auto-trait proof for the canonical RegionSet storage owner.

#![cfg(target_pointer_width = "64")]

use core::mem::{align_of, needs_drop, size_of};

use dreamvm_term::RegionSetOwner;

fn assert_send<T: Send>() {}

#[test]
fn region_set_owner_is_move_only_send_storage() {
    assert_send::<RegionSetOwner>();
    assert_eq!(size_of::<RegionSetOwner>(), 24);
    assert_eq!(align_of::<RegionSetOwner>(), 8);
    assert!(needs_drop::<RegionSetOwner>());
}
