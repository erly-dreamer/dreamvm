//! `ResourceRef` re-export.
//!
//! `ResourceRef` moved to `dreamvm-term` at v0.4 P1 (see `erased.rs` for the
//! rationale). This module re-exports it for this crate's internal use and for
//! consumers that previously imported `dreamvm_resources::ResourceRef`.

pub use dreamvm_term::ResourceRef;
