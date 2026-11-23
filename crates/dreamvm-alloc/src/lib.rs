//! Attribute a VM's heap allocations to accounting categories.
//!
//! DREAM answers `erlang:memory/0,1` from live allocation counts, so it needs
//! to know which allocations belong to which VM and to which category
//! (processes, atoms, binaries, code, ETS, or other VM memory). This crate
//! counts requested bytes per category without changing who owns or frees
//! any allocation.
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
//!   jemalloc backend (feature `jemalloc`) places each origin's blocks in its
//!   own arena and reads the origin from where the block lives; any other
//!   backend keeps a slim address index.
//! - [`OriginAllocator`] is an allocator handle for allocator-aware
//!   containers. It captures the current scope's account when created and
//!   charges that account directly, without an index entry or a lookup. It does this only
//!   after [`Allocator::observe_global`] has confirmed that the installed
//!   global allocator is this crate's `Allocator`; before that, a handle
//!   behaves like the ordinary global allocator.
//! - [`VmAccounting::snapshot`] reports the category totals. It refuses until
//!   the embedder calls [`VmAccounting::certify_complete_contexts`], promising
//!   that every allocating VM context enters a scope, with the
//!   [`GlobalObservation`] that `observe_global` returns.
//!
//! Counting is exact: each allocation's requested size is charged once, and
//! released once when it is freed. Copies and shared references add nothing.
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
    #[cfg(not(feature = "jemalloc"))]
    #[global_allocator]
    pub(crate) static GLOBAL: crate::Allocator<std::alloc::System> = crate::Allocator::system();

    // With the `jemalloc` feature the whole suite runs against the arena
    // provider, as the CLI does.
    #[cfg(feature = "jemalloc")]
    #[global_allocator]
    pub(crate) static GLOBAL: crate::Allocator<tikv_jemallocator::Jemalloc> =
        crate::Allocator::from_allocator(tikv_jemallocator::Jemalloc);
}
