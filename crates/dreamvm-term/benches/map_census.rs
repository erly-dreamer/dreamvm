//! Normal-library owning map construction consumer.

#[cfg(feature = "jemalloc-provider")]
#[global_allocator]
static GLOBAL: dreamvm_alloc::Allocator<tikv_jemallocator::Jemalloc> =
    dreamvm_alloc::Allocator::from_allocator(tikv_jemallocator::Jemalloc);

fn main() {
    dreamvm_term::run_map_census_consumer();
}
