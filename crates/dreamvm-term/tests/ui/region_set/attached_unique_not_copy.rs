use dreamvm_term::AttachedUnique;

fn assert_copy<T: Copy>() {}

fn main() {
    assert_copy::<AttachedUnique>();
}
