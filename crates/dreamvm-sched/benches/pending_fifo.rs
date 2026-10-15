//! Fixed-work pending FIFO comparison through the normal owning library.

#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::pending_fifo_benchmark();
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    eprintln!("pending FIFO affinity qualification requires Linux without loom");
    std::process::exit(1);
}
