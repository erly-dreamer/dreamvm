//! Track live requested heap bytes by allocation origin.
//!
//! DREAM uses origin accounts for native actor allocation diagnostics.
//! Embedders can also opt in to per-VM category snapshots. DREAM's
//! `erlang:memory/0,1` reads the runtime's heap, process, and atom metrics
//! separately from these snapshots.
//!
//! # The model
//!
//! - An **account** is a counter of live requested bytes. [`VmAccounting`]
//!   owns one account per [`AllocationCategory`].
//! - A **scope** is the account that new allocations on the current thread
//!   are charged to. [`AccountingContext::enter`] and
//!   [`AccountingContext::with_scope`] set it and restore the previous scope
//!   when they end. Allocations made with no scope set are host allocations
//!   and are not counted.
//! - [`Allocator`] wraps the process's real allocator and is installed as the
//!   global allocator (the `dreamvm` CLI does this). When it allocates inside a
//!   scope, it charges that scope's account and finds the block's origin again
//!   when the block is freed, on any thread, whatever scope is active then. A
//!   jemalloc backend (feature `jemalloc` on 64-bit Unix) can place blocks in
//!   per-origin arenas on opted-in threads, so placed blocks skip the address
//!   index and its shard locks. The other global paths use the index.
//! - [`OriginAllocator`] is an allocator handle for allocator-aware
//!   containers. After [`Allocator::observe_global`] confirms the installed
//!   wrapper, a handle captures an active owned account when available and
//!   charges it directly. When placement is unavailable it allocates directly
//!   through the backend. A handle created before observation uses the ordinary
//!   global allocator. See [`capture_allocator`] for raw scopes.
//! - [`VmAccounting::snapshot`] reports the category totals. It refuses until
//!   the embedder calls [`VmAccounting::certify_complete_contexts`], promising
//!   that every allocating VM context enters a scope, with the
//!   [`GlobalObservation`] that `observe_global` returns.
//!
//! Counting is exact: each allocation's requested size is charged once, and
//! released once when it is freed. Sharing an existing allocation adds no
//! charge. A copy that allocates its own storage is charged for that storage.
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
