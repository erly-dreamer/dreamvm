//! Actual Scheduler natural-exit and constructed binding-component fixed work.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::selected_owner_exit_benchmark();
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("selected owner-exit comparison requires Linux without loom");
}
