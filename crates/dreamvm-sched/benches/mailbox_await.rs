//! Genuine mailbox-await service and explicitly labelled helper controls.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::mailbox_await_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("mailbox-await comparison requires Linux without loom");
}
