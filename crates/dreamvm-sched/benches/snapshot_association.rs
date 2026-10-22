//! Real BEAM map traversal after supported native persistent-owner delivery.
//!
//! Select DREAM_SNAPSHOT_SOURCE=ordinary (bulk at 3/32, point-grown above 32),
//! bulk (bulk construction at every size),
//! native (received Store base), or native_updated (one BEAM replacement).
//! DREAM_SNAPSHOT_KIND selects inline, compound, or collision keys. Sizes are
//! 3, 32, 33, 256, 1024 and 4096; operations are next, ordered, keys_values,
//! to_list and merge. Set DREAM_SNAPSHOT_ROUNDS and DREAM_SNAPSHOT_RETAINED too.
//! Output retains the requested source and names the actual builder separately.
//! Physical geometry and exact-hash collisions require the companion original-
//! root observer laws; this ordinary release consumer enables no observers.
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
