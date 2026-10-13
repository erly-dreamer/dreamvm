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
//!   scope, it charges that scope's account and records the block's address
//!   in an index, so the charge is released when the block is freed, on any
//!   thread, whatever scope is active then.
//! - [`OriginAllocator`] is an allocator handle for allocator-aware
//!   containers. It captures the current scope's account when created and
//!   charges that account directly, without an index entry. It does this only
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
mod index;
#[allow(unsafe_code)]
mod provider;
mod scope;

pub use accounting::{
    AccountingContext, AccountingError, AllocationCategory, AllocationSnapshot, GlobalObservation,
    VmAccounting, with_current_category,
};
pub use provider::{Allocator, OriginAllocator, capture_allocator};
pub use scope::{AccountingScopeGuard, capture_context};

/// The crate's own tests run with the observing allocator installed, as the
/// CLI does.
#[cfg(test)]
pub(crate) mod test_global {
    #[global_allocator]
    pub(crate) static GLOBAL: crate::Allocator<std::alloc::System> = crate::Allocator::system();
}
