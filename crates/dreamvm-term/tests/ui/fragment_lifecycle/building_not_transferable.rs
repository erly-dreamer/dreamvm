use dreamvm_term::LocalFragmentBuilding;

fn assert_transferable<T: Send + Sync>() {}

fn main() {
    assert_transferable::<LocalFragmentBuilding>();
}
