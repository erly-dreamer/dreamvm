//! Owning socket-registry component qualification with real process liveness.

#[cfg(target_os = "linux")]
fn main() {
    dreamvm_bif_inet::socket_exit_benchmark();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("socket exit component qualification requires Linux");
}
