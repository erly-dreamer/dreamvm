//! Fixed work through the actual VM signal queue and scheduler consumers.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::os_signal_drain_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("OS-signal comparison requires Linux without loom");
}
