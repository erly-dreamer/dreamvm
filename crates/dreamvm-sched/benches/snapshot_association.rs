//! Real BEAM map traversal after supported native persistent-owner delivery.
#[global_allocator]
static GLOBAL: dreamvm_alloc::Allocator<tikv_jemallocator::Jemalloc> =
    dreamvm_alloc::Allocator::from_allocator(tikv_jemallocator::Jemalloc);

#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    let observation = GLOBAL
        .observe_global()
        .expect("installed Jemalloc provider");
    dreamvm_sched::snapshot_association_benchmark(observation);
}
#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("snapshot comparison requires Linux without loom");
}
