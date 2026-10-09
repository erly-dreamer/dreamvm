//! Exact allocation-origin observation without replacing runtime value owners.
//!
//! Installing [`Allocator`] observes original requested allocations. Scoped
//! contexts assign them to a supplied accounting owner and category; imports
//! and clones preserve their original attribution. Complete runtime context
//! integration and used-block qualification are required before a memory query
//! can be supported. This crate does not identify VMs or implement that query.
#![deny(unsafe_code)]

mod accounting;
mod origin;
mod origin_index;
#[allow(unsafe_code)]
mod provider;

pub use accounting::{
    AccountingContext, AccountingError, AllocationCategory, AllocationSnapshot, GlobalObservation,
    VmAccounting, capture_context, with_current_category,
};
pub use origin::{AccountingScopeGuard, Origin, OriginAccount, OriginSnapshot};
pub use provider::Allocator;

#[cfg(feature = "origin-handles-qualification")]
pub use provider::{OriginAllocator, capture_allocator};
