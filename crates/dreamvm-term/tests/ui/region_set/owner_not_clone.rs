use dreamvm_term::RegionSetOwner;

fn assert_clone<T: Clone>() {}

fn main() {
    assert_clone::<RegionSetOwner>();
}
