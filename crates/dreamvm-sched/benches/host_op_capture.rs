//! Fixed work through the original BEAM drive and actual monitor/Port effects.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::host_op_capture_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("sender capture comparison requires Linux without loom");
}
