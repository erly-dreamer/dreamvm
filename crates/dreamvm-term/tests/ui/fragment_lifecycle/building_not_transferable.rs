use dreamvm_term::TupleConsFragmentBuilding;

fn assert_transferable<T: Send + Sync>() {}

fn main() {
    assert_transferable::<TupleConsFragmentBuilding>();
}
