//! Real-BEAM lists:seq/2,3 calls on actual same-VM scheduler homes.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::lists_seq_admission_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("sequence comparison requires Linux without loom");
}
