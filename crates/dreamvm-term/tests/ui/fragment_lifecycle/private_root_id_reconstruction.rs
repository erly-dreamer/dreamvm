use dreamvm_term::{FragmentOwnerGeneration, RootId};
use std::num::NonZeroU32;
use std::sync::Weak;

fn reconstruct(generation: FragmentOwnerGeneration) {
    let _root = RootId {
        domain: Weak::new(),
        generation,
        ordinal: NonZeroU32::new(1).unwrap(),
    };
}

fn main() {}
