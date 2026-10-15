//! Fixed-work callback ancestry classification controls.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::callback_ancestry_benchmark();
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    eprintln!("callback ancestry qualification requires Linux without loom");
    std::process::exit(2);
}
