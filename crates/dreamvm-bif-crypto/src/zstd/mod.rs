//! Native Rust implementations of the OTP `zstd` module's NIF primitives,
//! backed by libzstd.

mod backend;
#[doc(hidden)]
pub mod core_bifs;

#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;
