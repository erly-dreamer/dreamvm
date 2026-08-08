use dreamvm_term::RootId;

fn project(root: &RootId) {
    let _ = root.resolve();
    let _ = root.packed_coordinate();
}

fn main() {}
