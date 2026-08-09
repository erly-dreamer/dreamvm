use dreamvm_term::TermPublicationGuard;

fn assert_send<T: Send>() {}
fn assert_sync<T: Sync>() {}

fn main() {
    assert_send::<TermPublicationGuard<'static, 'static>>();
    assert_sync::<TermPublicationGuard<'static, 'static>>();
}
