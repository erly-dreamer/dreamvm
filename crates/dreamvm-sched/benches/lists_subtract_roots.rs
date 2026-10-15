//! Real-BEAM lists:subtract/2 on actual same-VM scheduler homes.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::lists_subtract_roots_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("subtraction comparison requires Linux without loom");
}
