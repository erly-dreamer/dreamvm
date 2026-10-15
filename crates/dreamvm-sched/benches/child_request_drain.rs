//! Fixed child-request work through the original scheduler consumer.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::child_request_drain_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("child-request comparison requires Linux without loom");
}
