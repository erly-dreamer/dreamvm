//! Bit-granular bitstring representation (`Repr::BitBinary`).
//!
//! `BitBinary` is a bit-offset / bit-length view over shared backing bytes.
//! It carries the OTP roles of `ErlSubBits` (a `start`/`end` bit view) and
//! `BinRef` (the shared, refcounted backing store) fused into one Rust value
//! (`erts/emulator/beam/erl_bits.h:60` `struct erl_sub_bits`,
//! `erl_bits.h:135` `struct bin_ref`). See
//! `docs/design/bit-level-binary-representation.md` Section 3.
//!
//! ## Canonical-repr invariant (load-bearing)
//!
//! A byte-aligned, whole-byte value is **always** `Repr::Binary(Vec<u8>)`,
//! never `BitBinary`. The single constructor [`crate::Term::bitstring`]
//! enforces this by eagerly demoting any byte-aligned view back to the
//! `Repr::Binary` fast path -- exactly the way `Term::bigint` demotes an
//! in-range bignum to `Repr::Int`. This keeps `Eq` / `Ord` / `Hash` sound
//! (one canonical `Repr` per value) and keeps every existing byte-aligned
//! consumer (ETF, ETS keys, `Display`, send) byte-for-byte unchanged.
//! See the design doc Section 3.2 (design risk #1).
//!
//! As of bit-binary chunk 1 nothing in the interpreter *constructs* a
//! sub-byte `BitBinary` yet (the match/construct sites are chunks 2-3), so
//! no genuinely sub-byte value can flow through the term layer. The
//! comparison / hash / display logic below is nonetheless implemented
//! bit-accurately so that when chunks 2-3 land, the term surface is already
//! correct rather than pinned to a wrong byte-granular shape.

use std::sync::Arc;

/// A bit-granular bitstring: `bit_len` significant bits starting at
/// `bit_offset` within `data`.
///
/// Bits are numbered MSB-first within each byte (BEAM bit order;
/// `erl_bits.c` always reads from the most significant bit down). The
/// backing bytes are shared via [`Arc`], so sub-binaries and message sends
/// can alias storage without copying. `Arc`'s atomic refcount is the
/// refc-binary semantic.
///
/// Mirrors OTP's `ErlSubBits` (`erl_bits.h:60`): `bit_offset` is `start`,
/// `bit_len` is `end - start`. `u64` (not `usize`) matches OTP's `Uint`
/// fields and the `MAX_BITS = 1 << 48` cap in `binary_builder.rs`, and keeps
/// the type identical across 32/64-bit targets.
///
/// ## Invariant
///
/// A `BitBinary` reachable through [`crate::Term`] is **never** byte-aligned
/// (`bit_offset % 8 == 0 && bit_len % 8 == 0`): the [`crate::Term::bitstring`]
/// constructor demotes those to `Repr::Binary`. Comparison and hashing rely
/// on this for the canonical-repr soundness argument, but they do not assume
/// it for correctness -- the bit-level helpers are total over any offset.
#[derive(Clone)]
pub struct BitBinary {
    /// Shared backing bytes. Bits are MSB-first within each byte.
    data: Arc<[u8]>,
    /// First significant bit, measured from the MSB of `data[0]`.
    /// OTP's `ErlSubBits.start`.
    bit_offset: u64,
    /// Number of significant bits. OTP's `ErlSubBits.end - start`.
    bit_len: u64,
}

impl BitBinary {
    /// Construct a `BitBinary` from its raw fields.
    ///
    /// This is the *uncanonicalised* constructor: it does **not** demote a
    /// byte-aligned view. Callers in `dreamvm-term` go through
    /// [`crate::Term::bitstring`], which enforces the canonical-repr
    /// invariant. This raw form exists for the term layer's own use (the
    /// constructor and its tests).
    #[inline]
    pub(crate) fn new(data: Arc<[u8]>, bit_offset: u64, bit_len: u64) -> Self {
        BitBinary {
            data,
            bit_offset,
            bit_len,
        }
    }

    /// The shared backing bytes.
    #[inline]
    pub fn data(&self) -> &Arc<[u8]> {
        &self.data
    }

    /// First significant bit, measured from the MSB of `data[0]`.
    #[inline]
    pub fn bit_offset(&self) -> u64 {
        self.bit_offset
    }

    /// Number of significant bits.
    #[inline]
    pub fn bit_len(&self) -> u64 {
        self.bit_len
    }

    /// Whether this view is a whole number of bytes aligned to a byte
    /// boundary. The canonical-repr invariant means this is `false` for any
    /// `BitBinary` reachable through a `Term`; the accessor is total so
    /// callers (e.g. `Term::as_binary`) can stay defensive.
    #[inline]
    pub fn is_byte_aligned(&self) -> bool {
        self.bit_offset.is_multiple_of(8) && self.bit_len.is_multiple_of(8)
    }

    /// Read one bit at significant-bit index `idx` (0-based from the start of
    /// the view), MSB-first within each byte. Matches `BinaryMatchContext`'s
    /// `bit_at` (`erl_bits.c` bit order).
    #[inline]
    fn bit_at(&self, idx: u64) -> u8 {
        let abs = self.bit_offset + idx;
        let byte = self.data[(abs / 8) as usize];
        let shift = 7 - (abs % 8);
        (byte >> shift) & 1
    }

    /// Materialise the significant bits into a fresh, offset-0 byte buffer
    /// plus the count of trailing bits in the final byte.
    ///
    /// The returned `Vec` holds `ceil(bit_len / 8)` bytes; the trailing
    /// `tail_bits` significant bits occupy the most-significant positions of
    /// the final byte (BEAM storage layout). When `bit_len` is a multiple of 8
    /// `tail_bits` is 0. This is the offset-normalised form OTP's `make_hash2`
    /// (`erl_term_hashing.c` ~line 1270) and ETF `BIT_BINARY_EXT` both consume:
    /// full bytes hashed via `block_hash`, trailing bits via `HCONST_15`.
    ///
    /// O(bit_len); used off the hot path (a sub-byte bitstring used as a
    /// hash/ETS key). Returns `(bytes, tail_bits)`.
    pub fn to_canonical_bytes(&self) -> (Vec<u8>, u8) {
        let total_bytes = self.bit_len.div_ceil(8) as usize;
        let mut out = vec![0u8; total_bytes];
        for i in 0..self.bit_len {
            let bit = self.bit_at(i);
            // MSB-first packing within each output byte, mirroring storage.
            out[(i / 8) as usize] |= bit << (7 - (i % 8));
        }
        let tail_bits = (self.bit_len % 8) as u8;
        (out, tail_bits)
    }
}

/// Compare two bitstrings (each given as `data`, `bit_offset`, `bit_len`) in
/// BEAM term order: bit-by-bit MSB-first up to the shorter length, then by
/// bit length.
///
/// OTP source: `erts/emulator/beam/utils.c` `compare_terms` BITSTRING case
/// (line ~2322): `erts_cmp_bits(...MIN(a_size, b_size))`, then
/// `a_size < b_size ? -1 : (a_size == b_size ? 0 : 1)`. A whole-byte binary
/// and a sub-byte bitstring share rank 10 and compare against each other this
/// way.
pub(crate) fn compare_bits(
    a_data: &[u8],
    a_offset: u64,
    a_len: u64,
    b_data: &[u8],
    b_offset: u64,
    b_len: u64,
) -> std::cmp::Ordering {
    let min_len = a_len.min(b_len);
    for i in 0..min_len {
        let abit = read_bit(a_data, a_offset + i);
        let bbit = read_bit(b_data, b_offset + i);
        match abit.cmp(&bbit) {
            std::cmp::Ordering::Equal => {}
            ne => return ne,
        }
    }
    a_len.cmp(&b_len)
}

/// Whether two bitstrings are bit-for-bit identical (same length, same bits).
/// Mirrors `compare_bits(...) == Equal` but short-circuits on the length
/// mismatch first, matching OTP `=:=` (`erl_bif_op.c` `seqeq`).
#[inline]
pub(crate) fn bits_eq(
    a_data: &[u8],
    a_offset: u64,
    a_len: u64,
    b_data: &[u8],
    b_offset: u64,
    b_len: u64,
) -> bool {
    a_len == b_len
        && compare_bits(a_data, a_offset, a_len, b_data, b_offset, b_len)
            == std::cmp::Ordering::Equal
}

/// Read one bit at absolute significant-bit index `idx`, MSB-first within
/// each byte. Free function so `compare_bits` can read from a raw `&[u8]`
/// (a `Repr::Binary` has offset 0) without constructing a `BitBinary`.
#[inline]
fn read_bit(data: &[u8], idx: u64) -> u8 {
    let byte = data[(idx / 8) as usize];
    let shift = 7 - (idx % 8);
    (byte >> shift) & 1
}

impl std::hash::Hash for BitBinary {
    /// Hash consistent with `Eq` on a bit-for-bit basis.
    ///
    /// A `BitBinary` is hashed by its significant bits and bit length, NOT by
    /// its raw backing bytes (two views with different offsets but the same
    /// significant bits must hash equal). The canonical-repr invariant means
    /// a `BitBinary` is never byte-aligned, so it never needs to hash-collide
    /// with a `Repr::Binary`; the bit length distinguishes them. The
    /// discriminant byte is written by `Term`'s `Hash` impl (rank 10), not
    /// here.
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.bit_len.hash(state);
        for i in 0..self.bit_len {
            self.bit_at(i).hash(state);
        }
    }
}

impl std::fmt::Debug for BitBinary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "BitBinary(offset={}, len={}, data={:?})",
            self.bit_offset, self.bit_len, self.data
        )
    }
}

/// Write the OTP `<<b0,b1,...,Last:N>>` body for a bitstring view into `f`.
///
/// OTP source: `erts/emulator/beam/erl_printf_term.c` `write_binary_body`:
/// full bytes are printed comma-separated as decimals; a trailing sub-byte
/// tail is printed as `Value:Bits`, where `Value` is the tail bits read
/// MSB-first as an unsigned integer. The `<<` / `>>` delimiters are written
/// by the caller (`display_term`).
pub(crate) fn display_bits(
    f: &mut std::fmt::Formatter<'_>,
    data: &[u8],
    bit_offset: u64,
    bit_len: u64,
) -> std::fmt::Result {
    let full_bytes = bit_len / 8;
    let tail_bits = bit_len % 8;

    let mut first = true;
    for byte_idx in 0..full_bytes {
        if !first {
            write!(f, ",")?;
        }
        first = false;
        let mut value: u8 = 0;
        for bit in 0..8 {
            value = (value << 1) | read_bit(data, bit_offset + byte_idx * 8 + bit);
        }
        write!(f, "{value}")?;
    }

    if tail_bits > 0 {
        if !first {
            write!(f, ",")?;
        }
        let mut value: u64 = 0;
        for bit in 0..tail_bits {
            value = (value << 1) | u64::from(read_bit(data, bit_offset + full_bytes * 8 + bit));
        }
        write!(f, "{value}:{tail_bits}")?;
    }

    Ok(())
}
