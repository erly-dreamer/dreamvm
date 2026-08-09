use dreamvm_term::AttachedUnique;

fn assert_clone<T: Clone>() {}

fn main() {
    assert_clone::<AttachedUnique>();
}
