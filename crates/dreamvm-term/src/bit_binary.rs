//! Bit-granular bitstring representation (`Repr::BitBinary`).
//!
//! `BitBinary` is a bit-offset / bit-length view over immutable backing bytes.
//! It carries the OTP roles of `ErlSubBits` (a `start`/`end` bit view) and
//! `BinRef` (the shared, refcounted backing store) fused into one Rust value.
//!
//! ## Canonical representation
//!
//! A value whose bit length is divisible by eight is always `Repr::Binary`,
//! regardless of its offset into the backing bytes. The single constructor
//! [`crate::Term::bitstring`] enforces this, repacking an unaligned view when
//! necessary. `BitBinary` is reserved for values with a partial final byte.
//! This keeps predicates, equality, ordering, and hashing independent of the
//! hidden backing layout.

use crate::NativeResourceBinaryLease;
use crate::binary_data::ON_HEAP_BINARY_LIMIT;
use crate::binary_storage::{BinaryRefcInfo, BinaryStorage};

/// OTP's largest on-heap bitstring (`ERL_ONHEAP_BITS_LIMIT`), in bits.
pub(crate) const ON_HEAP_BITS_LIMIT: u64 = (ON_HEAP_BINARY_LIMIT as u64) * 8;

#[cfg(not(feature = "term-heap-kernel-migration"))]
const LEGACY_WRITER_OFFSET_FLAG: u64 = 1 << 63;

/// A requested bitstring view extends beyond its backing bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitstringBoundsError {
    /// First requested bit, measured from the start of the backing bytes.
    pub bit_offset: u64,
    /// Number of requested bits.
    pub bit_len: u64,
    /// Size of the backing storage in bytes.
    pub backing_bytes: usize,
}

impl std::fmt::Display for BitstringBoundsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "bitstring view at offset {} with length {} exceeds {} backing bytes",
            self.bit_offset, self.bit_len, self.backing_bytes
        )
    }
}

impl std::error::Error for BitstringBoundsError {}

/// A bit-granular bitstring: `bit_len` significant bits starting at
/// `bit_offset` within `data`.
///
/// Bits are numbered MSB-first within each byte (BEAM bit order;
/// `erl_bits.c` always reads from the most significant bit down). The
/// Ordinary backing bytes use [`std::sync::Arc`]. Small extracted values own
/// right-sized storage; large extracted values and message sends can share
/// either that ordinary root or a cold native-resource binary lease without
/// copying. Atomic root ownership is the refc-binary semantic.
///
/// Mirrors OTP's `ErlSubBits`: `bit_offset` is `start`, `bit_len` is
/// `end - start`. `u64` (not `usize`) matches OTP's `Uint` fields and the
/// `MAX_BITS = 1 << 48` cap in `binary_builder.rs`, and keeps the type
/// identical across 32/64-bit targets.
///
/// ## Invariant
///
/// A `BitBinary` reachable through [`crate::Term`] always has a bit length
/// that is not divisible by eight. [`crate::Term::bitstring`] converts
/// whole-byte-length values to `Repr::Binary`, repacking them when their
/// backing offset is unaligned. The bit-level helpers remain total over every
/// view accepted by [`crate::Term::try_bitstring`].
#[derive(Clone)]
pub struct BitBinary {
    /// Shared backing bytes. Bits are MSB-first within each byte.
    data: BinaryStorage,
    /// First significant bit, measured from the MSB of `data[0]`.
    /// OTP's `ErlSubBits.start`.
    bit_offset: u64,
    /// Number of significant bits. OTP's `ErlSubBits.end - start`.
    bit_len: u64,
}

impl BitBinary {
    /// Construct a `BitBinary` from its raw fields.
    ///
    /// This is the uncanonicalized constructor. Callers expose the result
    /// through [`crate::Term::bitstring`], which converts whole-byte-length
    /// values to ordinary binaries.
    #[inline]
    pub(crate) fn new(data: BinaryStorage, bit_offset: u64, bit_len: u64) -> Self {
        BitBinary {
            data,
            bit_offset,
            bit_len,
        }
    }

    /// Construct the exact wrapper for one legacy writable accumulator.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[inline]
    pub(crate) fn new_legacy_writable(data: BinaryStorage, bit_offset: u64, bit_len: u64) -> Self {
        debug_assert_eq!(bit_offset, 0);
        BitBinary {
            data,
            bit_offset: LEGACY_WRITER_OFFSET_FLAG,
            bit_len,
        }
    }

    /// Construct a large view while preserving its storage root.
    ///
    /// Callers apply OTP's 512-bit small-copy threshold before entering this
    /// constructor. A small value must never retain this root.
    #[inline]
    pub(crate) fn new_retained(data: BinaryStorage, bit_offset: u64, bit_len: u64) -> Self {
        debug_assert!(bit_len > ON_HEAP_BITS_LIMIT);
        BitBinary {
            data,
            bit_offset,
            bit_len,
        }
    }

    /// The shared backing bytes.
    #[inline]
    pub fn data(&self) -> &[u8] {
        self.data.as_slice()
    }

    /// Clone the immutable backing and retained root.
    #[inline]
    pub(crate) fn storage(&self) -> BinaryStorage {
        self.data.clone()
    }

    #[inline]
    pub(crate) fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        self.data.native_resource_lease()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn ordinary_data(&self) -> Option<&std::sync::Arc<[u8]>> {
        self.data.ordinary_arc()
    }

    /// First significant bit, measured from the MSB of `data[0]`.
    #[inline]
    pub fn bit_offset(&self) -> u64 {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            self.bit_offset & !LEGACY_WRITER_OFFSET_FLAG
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            self.bit_offset
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[inline]
    pub(crate) fn is_legacy_writer_qualified(&self) -> bool {
        self.bit_offset & LEGACY_WRITER_OFFSET_FLAG != 0
    }

    /// Number of significant bits.
    #[inline]
    pub fn bit_len(&self) -> u64 {
        self.bit_len
    }

    /// Bytes retained by this bitstring for
    /// `binary:referenced_byte_size/1`.
    ///
    /// OTP copies an extracted value through 512 bits into `ErlHeapBits`; the
    /// BIF reports `BYTE_SIZE`, which floors a partial final byte. Larger
    /// values retain their `BinRef` and report its allocation. A binary
    /// accumulator is a refc binary at every size, so it reports its
    /// allocation even when the accumulated value is a few bits.
    #[inline]
    pub(crate) fn referenced_byte_size(&self) -> usize {
        if self.data.is_writable() {
            return self.data.retained_byte_size();
        }
        if self.bit_len <= ON_HEAP_BITS_LIMIT {
            (self.bit_len / 8) as usize
        } else {
            self.data.retained_byte_size()
        }
    }

    /// Descriptor when this value retains a refcounted root rather than being
    /// modelled as OTP's small on-heap bitstring.
    #[inline]
    pub(crate) fn refc_info(&self) -> Option<BinaryRefcInfo> {
        if self.bit_len <= ON_HEAP_BITS_LIMIT && !self.data.is_retained() {
            return None;
        }
        Some(self.data.refc_info())
    }

    /// Read one bit at significant-bit index `idx` (0-based from the start of
    /// the view), MSB-first within each byte. Matches `BinaryMatchContext`'s
    /// `bit_at` (`erl_bits.c` bit order).
    #[inline]
    fn bit_at(&self, idx: u64) -> u8 {
        let abs = self.bit_offset() + idx;
        let byte = self.data.as_slice()[(abs / 8) as usize];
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
    /// and ETF `BIT_BINARY_EXT` both consume: full bytes hashed via
    /// `block_hash`, trailing bits via `HCONST_15`.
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
    /// significant bits must hash equal). A `BitBinary` never has a
    /// whole-byte length, so it cannot equal a `Repr::Binary`. The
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
            self.bit_offset(),
            self.bit_len,
            self.data.as_slice()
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
