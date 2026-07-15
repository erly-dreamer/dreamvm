//! `ResourceRef` re-export.
//!
//! `dreamvm-term` owns the canonical handle because resource terms live at that
//! layer. This crate re-exports it as part of the typed resource API.

pub use dreamvm_term::ResourceRef;
