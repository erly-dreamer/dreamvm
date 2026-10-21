//! Real BEAM map traversal after supported native persistent-owner delivery.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::snapshot_association_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("snapshot comparison requires Linux without loom");
}
