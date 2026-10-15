//! Actual BEAM fixation producers and selected natural-exit fixed work.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::ets_fixation_exit_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("ETS fixation exit comparison requires Linux without loom");
}
