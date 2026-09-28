//! Typed, destination-neutral conversion between Rust values and BEAM terms.
//!
//! [`Encode`] prepares a selected owner recipe; [`Decode`] advances a bounded
//! semantic read from an exact [`OwnedTerm`] source. A caller retains that
//! source on every capacity, pending, and failure result. Resident execution
//! words and process-heap borrows never appear in this public codec.
//!
//! `#[derive(Encode, Decode)]` builds protocol maps, tuples, lists, binaries,
//! and scalar values through the same selected contract. Application code
//! normally uses these derives through `dreamvm-native`.

extern crate self as dreamvm_nif;

/// Select the lexical codec implementation emitted by generated derives.
#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_nif_codec_boundary {
    (default { $($default:tt)* } selected { $($selected:tt)* }) => {
        $($selected)*
    };
}

mod selected;
pub use selected::*;

#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::{Decode, Encode, Inspect};

/// Trait-only path for facades that re-export derives separately.
#[doc(hidden)]
pub mod selected_traits {
    pub use crate::selected::{Decode, Encode};
}

pub mod imports;
