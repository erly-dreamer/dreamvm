//! Allocation-origin provider qualification, without a runtime consumer.
//!
//! The default build exposes no observer. The direct qualification feature
//! supplies an allocator candidate and dynamic origin accounts for its tests.
//! It does not identify VMs, classify memory, or implement a memory query.
#![cfg_attr(not(feature = "allocation-origin-qualification"), forbid(unsafe_code))]
#![cfg_attr(feature = "allocation-origin-qualification", deny(unsafe_code))]

#[cfg(feature = "allocation-origin-qualification")]
mod origin;
#[cfg(feature = "allocation-origin-qualification")]
mod origin_index;
#[cfg(feature = "allocation-origin-qualification")]
#[allow(unsafe_code)]
mod provider;

#[cfg(feature = "allocation-origin-qualification")]
pub use origin::{Origin, OriginAccount, OriginSnapshot};
#[cfg(feature = "allocation-origin-qualification")]
pub use provider::Allocator;
