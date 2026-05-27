//! `dreamvm-types`: erly-types adapter for JIT type-guarded entries.
//!
//! ## What this crate is
//!
//! Bridges `dreamvm-term`'s runtime `Repr` variants to the static type
//! information consumed by `dreamvm-jit-cranelift` (v0.4 C1). Provides
//! the type-tag enumeration and the guard-entry table that lets the JIT
//! emit specialised code paths for known-typed values without runtime
//! dispatch overhead.
//!
//! At v0.4 this is the erly-types adapter layer: DREAM's type information
//! surface maps erly's canonical type descriptors to the JIT's expected
//! operand types.
//!
//! ## Status (v0.4)
//!
//! Stub. Implementation lands in chunk B1. This crate exists to register
//! the workspace member and layer assignment ahead of the implementation
//! burst so stub crates do not cause `check-layers` failures in later
//! A/B chunks that declare a dependency on it.
//!
//! ## Layer
//!
//! Layer 6. Depends on `dreamvm-term` (layer 4). Does not depend on
//! `dreamvm-interp` or any runtime crate above layer 6.
//!
//! ## Runtime stance
//!
//! Pure data adapter; no I/O, no async. Per ADR 0002.

#[doc(hidden)]
pub fn stub_marker() {}
