use dreamvm_term::RegionSetOwner;

fn assert_sync<T: Sync>() {}

fn main() {
    assert_sync::<RegionSetOwner>();
}
