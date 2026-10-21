//! Normal-library owning map construction consumer.

#[cfg(feature = "jemalloc-provider")]
#[global_allocator]
static GLOBAL: dreamvm_alloc::Allocator<tikv_jemallocator::Jemalloc> =
    dreamvm_alloc::Allocator::from_allocator(tikv_jemallocator::Jemalloc);

fn main() {
    #[cfg(feature = "jemalloc-provider")]
    let observation = GLOBAL
        .observe_global()
        .expect("installed Jemalloc provider");
    #[cfg(feature = "jemalloc-provider")]
    let accounting = dreamvm_alloc::VmAccounting::try_new().expect("preparation origin");
    #[cfg(feature = "jemalloc-provider")]
    accounting.certify_complete_contexts(observation);
    #[cfg(feature = "jemalloc-provider")]
    let context = accounting.context(dreamvm_alloc::AllocationCategory::Processes);
    // This is host-thread preparation, without scheduler thread caches.
    #[cfg(feature = "jemalloc-provider")]
    let _scope = context.enter();
    dreamvm_term::run_map_census_consumer();
}
