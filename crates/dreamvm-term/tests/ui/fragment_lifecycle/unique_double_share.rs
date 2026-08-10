use dreamvm_term::SealedUniqueFragment;

fn share_twice(fragment: SealedUniqueFragment) {
    let _ = fragment.into_shared();
    let _ = fragment.into_shared();
}

fn main() {}
