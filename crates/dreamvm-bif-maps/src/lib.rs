//! Native `maps:*` BIF registrations on `dreamvm-core-bif`.
//!
//! Registers `maps:update/3`, `maps:take/2`, and `maps:from_keys/2` through
//! `CoreBifRegistration`. Core point and snapshot operations execute directly
//! in `dreamvm-core-bif` and `dreamvm-core-exec`, while higher-order iterators
//! run from OTP's loaded `maps.beam` module.

#[doc(hidden)]
pub mod core_bifs;

#[doc(hidden)]
pub use core_bifs::*;
