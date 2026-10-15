//! Socket exit component controls with actual shared scheduler owners.
#[cfg(target_os = "linux")]
fn main() {
    dreamvm_sched::socket_exit_benchmark();
}
#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("socket exit qualification requires Linux");
}
