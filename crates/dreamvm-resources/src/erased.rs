//! `ErasedResource` re-export.
//!
//! The trait lives in `dreamvm-term` so that `Repr::Resource(ResourceRef)` can
//! stay at layer 4 without making `dreamvm-term` depend on this layer-5 crate.
//!
//! This module re-exports the trait from `dreamvm-term` for use within this crate.
//! External consumers should import from `dreamvm-term` directly if they need
//! `ErasedResource`; the re-export here is for `ResourceInner<T>`'s `impl` block
//! which lives in `resource.rs`.

pub(crate) use dreamvm_term::ErasedResource;
