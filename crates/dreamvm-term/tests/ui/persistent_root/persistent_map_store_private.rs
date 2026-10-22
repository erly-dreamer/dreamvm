use dreamvm_term::PersistentMapStore;

fn access_kernel(store: &PersistentMapStore) {
    let _ = store.map;
}

fn main() {}
