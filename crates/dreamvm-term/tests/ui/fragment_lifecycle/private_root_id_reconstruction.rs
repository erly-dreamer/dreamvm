use dreamvm_term::{FragmentOwnerGeneration, RootId};
use std::sync::Weak;

fn reconstruct(generation: FragmentOwnerGeneration) {
    let _root = RootId {
        domain: Weak::new(),
        generation,
        selector: 1,
    };
}

fn main() {}
