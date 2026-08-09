use dreamvm_term::SchedulerTermLease;

fn assert_clone<T: Clone>() {}

fn main() {
    assert_clone::<SchedulerTermLease>();
}
