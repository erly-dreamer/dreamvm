//! Genuine Scheduler dispatch with fully converted unmatched mailbox prefixes.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::signal_readiness_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("signal readiness comparison requires Linux without loom");
}
