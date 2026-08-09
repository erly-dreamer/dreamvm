use dreamvm_term::AttachedUnique;

fn assert_send<T: Send>() {}
fn assert_sync<T: Sync>() {}

fn main() {
    assert_send::<AttachedUnique>();
    assert_sync::<AttachedUnique>();
}
