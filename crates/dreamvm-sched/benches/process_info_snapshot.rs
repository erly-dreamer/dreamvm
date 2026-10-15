//! Real-BEAM process-info queries with fixture-owned relationship populations.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::process_info_snapshot_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("process-info comparison requires Linux without loom");
}
