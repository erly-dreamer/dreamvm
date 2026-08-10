use dreamvm_term::{PersistentRoot, SharedFragmentRootGroup};

fn publish_twice(group: SharedFragmentRootGroup) {
    let _first = PersistentRoot::from_fragment_group(group, 0);
    let _second = PersistentRoot::from_fragment_group(group, 0);
}

fn main() {}
