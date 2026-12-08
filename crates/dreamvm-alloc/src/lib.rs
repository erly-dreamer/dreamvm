//! **Internal DREAM runtime crate for allocation accounting.**<br>
//! For the public Rust SDK, use [`dreamvm`](https://docs.rs/dreamvm) (`dreamvm = "0.1"`).
//!
//! [`Allocator`] tracks the requested size of each live allocation made in
//! an accounting scope. Freeing the block releases the charge from its
//! original account, even on another thread. [`AccountingContext::enter`]
//! and [`AccountingContext::with_scope`] select the account for new allocations.
//! Allocator-aware containers can use [`capture_allocator`] to obtain an
//! [`OriginAllocator`] for the current scope.
//!
//! [`VmAccounting`] keeps one account per [`AllocationCategory`]. To enable
//! [`VmAccounting::snapshot`], the host obtains a [`GlobalObservation`] from
//! [`Allocator::observe_global`] and calls [`VmAccounting::certify_complete_contexts`]
//! once all allocating VM contexts enter a scope. The Erlang `erlang:memory/0,1`
//! functions read separate runtime metrics.
#![deny(unsafe_code)]

mod account;
mod accounting;
#[allow(unsafe_code)]
mod provider;
mod scope;

pub use accounting::{
    AccountingContext, AccountingError, AllocationCategory, AllocationSnapshot, GlobalObservation,
    NativeAccount, VmAccounting, origin_live_bytes, with_current_category,
};
#[cfg(feature = "count-allocations")]
pub use provider::thread_allocations;
pub use provider::{
    Allocator, OriginAllocator, capture_allocator, flush_thread_caches, is_global_observed,
    use_thread_caches,
};
pub use scope::{AccountingScopeGuard, OriginSlotGuard, capture_context, enter_origin_slot};

/// The crate's own tests run with the observing allocator installed, as the
/// CLI does.
#[cfg(test)]
pub(crate) mod test_global {
    #[cfg(not(all(feature = "jemalloc", unix, target_pointer_width = "64")))]
    #[global_allocator]
    pub(crate) static GLOBAL: crate::Allocator<std::alloc::System> = crate::Allocator::system();

    #[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
    #[global_allocator]
    pub(crate) static GLOBAL: crate::Allocator<tikv_jemallocator::Jemalloc> =
        crate::Allocator::from_allocator(tikv_jemallocator::Jemalloc);
}
