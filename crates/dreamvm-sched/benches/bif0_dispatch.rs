//! Real compiled self/0 and node/0 on actual same-VM scheduler homes.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::bif0_dispatch_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("Bif0 comparison requires Linux without loom");
}
