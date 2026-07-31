//! Bit sequence, wire-compatible with `bitvec`'s `BitVec<u8, Msb0>` serde
//! representation.
//!
//! Gleam stores the bit pattern of an integer bit-array segment pattern as a
//! `bitvec::vec::BitVec<u8, Msb0>`. `bitvec` serialises a bit slice as a
//! four-field struct (`bitvec-1.0.1/src/serdes/slice.rs`, the version Gleam
//! 1.16.0's lockfile pins):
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
//!
//! ## Why these types validate
//!
//! `bitvec`'s decoder is not a plain derive: it rejects an `order` string that
//! is not its own `type_name`, a `width` that is not the register's bit count,
//! an `index` at or past that width, and a `head + bits` that runs past the
//! backing store. Mirroring the struct with a derived `Deserialize` would
//! accept all four -- fabricating a `BitSeq` that no `BitVec` can represent
//! from bytes `bitvec` itself refuses, which is the "coerce malformed input at
//! a format boundary" failure `docs/stewardship/resilience.md` rules out. It
//! would also let erly *write* a cache the compiler cannot read.
//!
//! So [`BitSeq`] and [`BitIdx`] are validated on construction, and their
//! `Deserialize` impls route through the constructors. The bounds are
//! `bitvec`'s, restated for `T = u8` and `O = Msb0`, the only instantiation
//! Gleam uses.
//!
//! One `bitvec` behaviour is deliberately *not* mirrored. `bitvec` serialises
//! the backing store through its `Domain` type, which masks the dead bits of a
//! partial edge element to zero on the way out, but its decoder does not
//! require them to be zero on the way in -- it stores whatever it is given and
//! ignores the dead bits thereafter. [`BitSeq`] therefore surfaces `data`
//! verbatim: rejecting nonzero dead bits would be narrower than the format,
//! and clearing them would be a decoder rewriting its input. The consequence
//! is that erly re-encodes a cache byte-for-byte where `bitvec` would
//! normalise it, which is the stronger of the two behaviours.
//!
//! Nothing in Gleam can currently produce one of these: the bit-array pattern
//! machinery is only written for an *inlinable* function, and Gleam's inlining
//! allowlist has no bit-array function on it. The checks are here because the
//! allowlist is explicitly temporary, not because a fixture exercises them --
//! `tests/constructed.rs` is what exercises them, by building a `BitSeq` and
//! handing the bytes to `bitvec`'s own decoder through `gleam-core`.

use serde::de::Error as _;
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The `order` string `bitvec` writes for `Msb0`.
pub const MSB0_ORDER: &str = "bitvec::order::Msb0";

/// Bit width of the storage element Gleam uses, `u8`.
const STORE_WIDTH: u8 = 8;

/// A [`BitSeq`] or [`BitIdx`] that `bitvec` would refuse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BitSeqError {
    /// The `order` field is not `bitvec`'s `type_name` for `Msb0`.
    #[error("bit order {order:?}, expected {MSB0_ORDER:?}")]
    UnknownOrder {
        /// The rejected order string.
        order: String,
    },

    /// The `width` field is not the storage element's bit count.
    #[error("head width {width}, expected {STORE_WIDTH}")]
    WrongWidth {
        /// The rejected width.
        width: u8,
    },

    /// The head index is at or past the storage element's width.
    #[error("head index {index} is not under the width {width}")]
    IndexOutOfRange {
        /// The rejected index.
        index: u8,
        /// The width it had to be under.
        width: u8,
    },

    /// The live bits run past the end of the backing store.
    #[error("{bits} live bits at head index {index} exceed the {capacity} bits of storage")]
    TooLong {
        /// Head index within the first element.
        index: u8,
        /// Number of live bits claimed.
        bits: u64,
        /// Bits available in the backing store.
        capacity: u64,
    },
}

/// The head-bit index of a [`BitSeq`].
///
/// Validated on construction: `width` is the storage element's bit count and
/// `index` is under it, matching `bitvec`'s `BitIdx` deserialiser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BitIdx {
    width: u8,
    index: u8,
}

impl BitIdx {
    /// Construct a head index.
    ///
    /// # Errors
    ///
    /// [`BitSeqError::WrongWidth`] unless `width` is 8, the bit count of the
    /// `u8` storage element Gleam uses; [`BitSeqError::IndexOutOfRange`] if
    /// `index` is not under `width`.
    pub fn new(width: u8, index: u8) -> Result<Self, BitSeqError> {
        if width != STORE_WIDTH {
            return Err(BitSeqError::WrongWidth { width });
        }
        if index >= width {
            return Err(BitSeqError::IndexOutOfRange { index, width });
        }
        Ok(Self { width, index })
    }

    /// Bit width of the storage element, always 8 for a `u8` store.
    #[must_use]
    pub fn width(self) -> u8 {
        self.width
    }

    /// Bit position within the first storage element.
    #[must_use]
    pub fn index(self) -> u8 {
        self.index
    }
}

/// A bit sequence as `bitvec` serialises it.
///
/// Validated on construction: see the module docs for the four invariants and
/// why a derived `Deserialize` would be wrong here.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BitSeq {
    order: String,
    head: BitIdx,
    bits: u64,
    data: Vec<u8>,
}

impl BitSeq {
    /// Construct a bit sequence.
    ///
    /// # Errors
    ///
    /// [`BitSeqError::UnknownOrder`] if `order` is not [`MSB0_ORDER`];
    /// [`BitSeqError::TooLong`] if `head.index() + bits` runs past the bits
    /// available in `data`.
    pub fn new(order: String, head: BitIdx, bits: u64, data: Vec<u8>) -> Result<Self, BitSeqError> {
        if order != MSB0_ORDER {
            return Err(BitSeqError::UnknownOrder { order });
        }
        let capacity = u64::try_from(data.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(u64::from(STORE_WIDTH));
        let needed = u64::from(head.index()).checked_add(bits);
        if needed.is_none_or(|needed| needed > capacity) {
            return Err(BitSeqError::TooLong {
                index: head.index(),
                bits,
                capacity,
            });
        }
        Ok(Self {
            order,
            head,
            bits,
            data,
        })
    }

    /// The `bitvec` bit-order type name, always [`MSB0_ORDER`].
    #[must_use]
    pub fn order(&self) -> &str {
        &self.order
    }

    /// Index of the first live bit within the first storage element.
    #[must_use]
    pub fn head(&self) -> BitIdx {
        self.head
    }

    /// Number of live bits.
    #[must_use]
    pub fn bits(&self) -> u64 {
        self.bits
    }

    /// The backing storage elements.
    #[must_use]
    pub fn data(&self) -> &[u8] {
        &self.data
    }
}

// The field names below are `bitvec`'s own (`FIELDS` in
// `bitvec/src/serdes.rs` and `bitvec/src/serdes/utils.rs`). They never reach
// the wire under `bincode::config::legacy()`, but they are what the
// differential suite compares the mirror by, so they have to match.

impl Serialize for BitIdx {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("BitIdx", 2)?;
        state.serialize_field("width", &self.width)?;
        state.serialize_field("index", &self.index)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for BitIdx {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename = "BitIdx")]
        struct Wire {
            width: u8,
            index: u8,
        }

        let wire = Wire::deserialize(deserializer)?;
        BitIdx::new(wire.width, wire.index).map_err(D::Error::custom)
    }
}

impl Serialize for BitSeq {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("BitSeq", 4)?;
        state.serialize_field("order", &self.order)?;
        state.serialize_field("head", &self.head)?;
        state.serialize_field("bits", &self.bits)?;
        state.serialize_field("data", &self.data)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for BitSeq {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename = "BitSeq")]
        struct Wire {
            order: String,
            head: BitIdx,
            bits: u64,
            data: Vec<u8>,
        }

        let wire = Wire::deserialize(deserializer)?;
        BitSeq::new(wire.order, wire.head, wire.bits, wire.data).map_err(D::Error::custom)
    }
}
