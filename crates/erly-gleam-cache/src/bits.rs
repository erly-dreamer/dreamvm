//! Bit sequence, wire-compatible with `bitvec`'s `BitVec<u8, Msb0>` serde
//! representation.
//!
//! Gleam stores the bit pattern of an integer bit-array segment pattern as a
//! `bitvec::vec::BitVec<u8, Msb0>`. `bitvec` serialises a bit slice as a
//! four-field struct (`bitvec-1.1.1/src/serdes/slice.rs`):
//!
//! ```text
//! order: &str    // `core::any::type_name::<O>()`, e.g. "bitvec::order::Msb0"
//! head:  BitIdx  // { width: u8, index: u8 }
//! bits:  u64     // length in bits
//! data:  [u8]    // the backing storage elements
//! ```
//!
//! The `order` field carries a Rust type name, which makes this the one
//! corner of the cache format whose bytes depend on a dependency's internal
//! type path rather than on anything Gleam declares. It is mirrored verbatim.

use serde::{Deserialize, Serialize};

/// The `order` string `bitvec` writes for `Msb0`.
pub const MSB0_ORDER: &str = "bitvec::order::Msb0";

/// A bit sequence as `bitvec` serialises it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BitSeq {
    /// The `bitvec` bit-order type name, e.g. `"bitvec::order::Msb0"`.
    pub order: String,
    /// Index of the first live bit within the first storage element.
    pub head: BitIdx,
    /// Number of live bits.
    pub bits: u64,
    /// The backing storage elements.
    pub data: Vec<u8>,
}

/// The head-bit index of a [`BitSeq`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BitIdx {
    /// Bit width of the storage element, always 8 for a `u8` store.
    pub width: u8,
    /// Bit position within the first storage element.
    pub index: u8,
}
