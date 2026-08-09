use dreamvm_term::RegionSetB4ObservationScope;

fn assert_send<T: Send>() {}
fn assert_sync<T: Sync>() {}

fn main() {
    assert_send::<RegionSetB4ObservationScope<'static>>();
    assert_sync::<RegionSetB4ObservationScope<'static>>();
}
