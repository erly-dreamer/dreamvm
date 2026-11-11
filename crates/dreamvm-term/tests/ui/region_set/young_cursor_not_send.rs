use dreamvm_term::YoungCursor;

fn assert_send<T: Send>() {}

fn main() {
    assert_send::<YoungCursor<'static>>();
}
