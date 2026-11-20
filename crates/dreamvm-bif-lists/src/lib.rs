//! Native `lists:*` BIF registrations on `dreamvm-core-bif`.
//!
//! Registers `lists:keymember/3`, `lists:keysearch/3`, and `lists:subtract/2`
//! through `CoreBifRegistration`. Remaining `lists` functions execute from
//! `dreamvm-core-bif`'s core table or OTP's loaded `lists.beam` module.

#[doc(hidden)]
pub mod core_bifs;

#[doc(hidden)]
pub use core_bifs::*;
