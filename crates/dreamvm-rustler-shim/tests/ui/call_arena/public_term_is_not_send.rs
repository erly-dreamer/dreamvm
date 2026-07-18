fn assert_send<T: Send>() {}
fn assert_sync<T: Sync>() {}

fn main() {
    assert_send::<rustler::Term<'static>>();
    assert_sync::<rustler::Term<'static>>();
}
