//! Fixed-work scheduler resource-finalizer qualification.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::resource_finalizer_benchmark();
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("resource finalizer qualification requires Linux without loom");
}
