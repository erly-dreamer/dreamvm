use dreamvm_term::ObjectStorageWord;

fn assert_send<T: Send>() {}

fn main() {
    assert_send::<ObjectStorageWord>();
}
