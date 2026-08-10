use dreamvm_term::{PersistentRoot, SharedFragmentRoot};

fn publish(root: SharedFragmentRoot) -> PersistentRoot {
    PersistentRoot::from_fragment_root(root)
}

fn main() {}
