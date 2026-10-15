//! Fixed real OTP crypto calls through the normal scheduler library.
#[cfg(target_os = "linux")]
fn main() {
    dreamvm_sched::crypto_aead_benchmark();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("the fixed crypto workload requires Linux affinity");
}
