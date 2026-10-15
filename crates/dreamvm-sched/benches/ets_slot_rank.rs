//! Real interpreted slot calls against an original same-VM shared table.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::ets_slot_rank_benchmark();
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("ETS slot comparison requires Linux without loom");
}
