//! `ErasedResource` re-export.
//!
//! The trait moved to `dreamvm-term` at v0.4 P1 so that `Repr::Resource(ResourceRef)`
//! can live at layer 4 without the layer inversion that would result from
//! dreamvm-term (layer 4) depending on dreamvm-resources (layer 5).
//!
//! This module re-exports the trait from `dreamvm-term` for use within this crate.
//! External consumers should import from `dreamvm-term` directly if they need
//! `ErasedResource`; the re-export here is for `ResourceInner<T>`'s `impl` block
//! which lives in `resource.rs`.

pub(crate) use dreamvm_term::ErasedResource;
