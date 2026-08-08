use dreamvm_term::ExecutionWord;

fn assert_send<T: Send>() {}

fn main() {
    assert_send::<ExecutionWord>();
}
