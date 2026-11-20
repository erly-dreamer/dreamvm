//! Native Rust implementations of the OTP `zstd` module's NIF primitives,
//! backed by libzstd.
//!
//! OTP's `zstd.beam` drives the low-level leaves for compression,
//! decompression, streaming contexts, dictionaries, and frame inspection.
//! The `CoreBifRegistration` entries register all 24 leaves over
//! `CoreBifEnv::resources` (`SharedColdResourceTable`) and `backend`.

mod backend;
#[doc(hidden)]
pub mod core_bifs;

#[doc(hidden)]
pub use core_bifs::*;
