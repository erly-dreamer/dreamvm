//! Binary pattern-match context and the bit-extraction primitives.
//!
//! BEAM binary matching consumes a binary left-to-right, a field at a time.
//! The position is held in a *match context* (`erts_bs_start_match_3` builds
//! one from a binary, `ErlSubBits` in OTP). DREAM mirrors that with
//! [`BinaryMatchContext`]: a shared reference to the base bytes plus a current
//! bit offset and a total bit length.
//!
//! # Representation note
//!
//! DREAM's `Repr::Binary` is byte-granular (`Vec<u8>`): it cannot represent a
//! bitstring whose length is not a whole number of bytes, nor a sub-binary
//! that starts at a non-byte-aligned bit offset. The full bit-level
//! heap-binary / refc-binary / sub-binary representation lands with the GC
//! binary rework (the same work that owns binary *construction*, chunk A2).
//!
//! Consequently the match context tracks bit-level offsets internally (so the
//! extraction math is exactly BEAM's), but the *terms it produces*
//! (`get_tail`, fixed-size `binary` extraction) are only representable when
//! the result is byte-aligned and a whole number of bytes. A non-byte-aligned
//! binary/tail result raises a documented error rather than silently
//! returning wrong bytes; see [`BitExtractError::Unaligned`].
//!
//! The base bytes are shared via `Arc<[u8]>` so a match context and any
//! sub-binaries it spawns alias the original storage without copying -- no
//! `unsafe`, no per-field clone of the underlying bytes.

use std::sync::Arc;

use num_bigint::BigInt as NumBigInt;

use crate::Term;

/// Field flags for a binary-match segment.
///
/// Mirrors the `BSF_*` bits in OTP `erts/emulator/beam/erl_bits.h:461-465`:
/// `BSF_ALIGNED=1`, `BSF_LITTLE=2`, `BSF_SIGNED=4`, `BSF_EXACT=8`,
/// `BSF_NATIVE=16`. Only `little`, `signed`, and `native` carry matching
/// semantics; the rest are construction or alignment hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FieldFlags {
    /// Little-endian byte order (otherwise big-endian). `BSF_LITTLE`.
    pub little: bool,
    /// Two's-complement signed interpretation (otherwise unsigned). `BSF_SIGNED`.
    pub signed: bool,
    /// Native endianness. `BSF_NATIVE`. Resolved to the host byte order at
    /// extraction time.
    pub native: bool,
}

impl FieldFlags {
    /// Construct from the raw `BSF_*` bitfield as it appears in BEAM bytecode.
    ///
    /// OTP source: `erts/emulator/beam/erl_bits.h:461-465`.
    pub fn from_bits(bits: u64) -> Self {
        FieldFlags {
            little: bits & 0x02 != 0,
            signed: bits & 0x04 != 0,
            native: bits & 0x10 != 0,
        }
    }

    /// Resolve `native` to a concrete `little` value using the host byte
    /// order, leaving `little`/`signed` otherwise intact.
    ///
    /// OTP resolves `native` at runtime via the C compiler's endianness
    /// (`erl_bits.c` reads `BSF_NATIVE` then dispatches on `BIG_ENDIAN`).
    fn resolved_little(self) -> bool {
        if self.native {
            cfg!(target_endian = "little")
        } else {
            self.little
        }
    }
}

/// A binary pattern-match context: a position cursor over shared base bytes.
///
/// Built by `bs_start_match3`/`bs_start_match4` from a binary, threaded
/// through a `bs_match` command list, and discarded when matching completes.
/// It is an internal interpreter value, never a user-visible BEAM term: it
/// must never appear in a mailbox, an escaping register, or ETF output. This
/// mirrors OTP, where the match context (`ErlSubBits` flagged
/// `ERL_SUB_BITS_FLAGS_MATCH_CONTEXT`) is not a term ordinary code can inspect.
///
/// OTP source: `erts/emulator/beam/erl_bits.c` `erts_bs_start_match_3:81`
/// (`ErlSubBits` with `start`/`end` bit offsets over a shared base).
#[derive(Debug, Clone)]
pub struct BinaryMatchContext {
    /// The base bytes, shared with the source binary and any sub-binaries.
    base: Arc<[u8]>,
    /// Current bit offset into `base` (BEAM's `sb->start`).
    bit_pos: usize,
    /// Total bit length available (BEAM's `sb->end`). For a whole binary this
    /// is `base.len() * 8`.
    bit_len: usize,
}

/// Why a bit-extraction or sub-binary build could not be completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitExtractError {
    /// The context does not hold the requested number of bits. Maps to a
    /// match failure (branch to the `fail` label), exactly as OTP returns
    /// `THE_NON_VALUE` from `erts_bs_get_integer_2` when
    /// `sb->end - sb->start < num_bits`.
    NotEnoughBits,
    /// The requested binary/tail result is not byte-aligned or not a whole
    /// number of bytes, so it cannot be represented by DREAM's byte-granular
    /// `Repr::Binary`. Tracked as a deferral pending the bit-level binary
    /// representation (the GC binary rework / chunk A2).
    Unaligned,
}

impl BinaryMatchContext {
    /// Build a match context spanning the whole of `bytes`.
    ///
    /// OTP analogue: `erts_bs_start_match_3` (`erl_bits.c:81`) initialises an
    /// `ErlSubBits` with `start = 0`, `end = NBITS(size)`.
    pub fn from_bytes(bytes: Arc<[u8]>) -> Self {
        let bit_len = bytes.len() * 8;
        BinaryMatchContext {
            base: bytes,
            bit_pos: 0,
            bit_len,
        }
    }

    /// Bits remaining between the current position and the end.
    #[inline]
    pub fn bits_remaining(&self) -> usize {
        self.bit_len - self.bit_pos
    }

    /// The current bit position (BEAM's `sb->start`).
    #[inline]
    pub fn bit_pos(&self) -> usize {
        self.bit_pos
    }

    /// The total bit length (BEAM's `sb->end`).
    #[inline]
    pub fn bit_len(&self) -> usize {
        self.bit_len
    }

    /// Set the current bit position (used by `bs_set_position`).
    #[inline]
    pub fn set_bit_pos(&mut self, pos: usize) {
        self.bit_pos = pos;
    }

    /// Read one big-endian bit at absolute bit index `idx` of the base.
    ///
    /// Bits are numbered MSB-first within each byte, matching BEAM's bit
    /// order (`erl_bits.c` always reads from the most significant bit down).
    #[inline]
    fn bit_at(&self, idx: usize) -> u64 {
        let byte = self.base[idx / 8];
        let shift = 7 - (idx % 8);
        ((byte >> shift) & 1) as u64
    }

    /// Extract `num_bits` as an integer term and advance the position.
    ///
    /// Implements the same numeric semantics as `erts_bs_get_integer_2`
    /// (`erl_bits.c:170`): bits are read MSB-first; big-endian assembles the
    /// most-significant byte first; little-endian reverses byte order; the
    /// `signed` flag applies two's-complement sign extension from the top
    /// bit. Results outside `i64` become `Repr::BigInt`, mirroring OTP's
    /// small-vs-bignum normalisation.
    ///
    /// `num_bits == 0` yields integer `0` (OTP `SMALL_ZERO`).
    pub fn get_integer(
        &mut self,
        num_bits: usize,
        flags: FieldFlags,
    ) -> Result<Term, BitExtractError> {
        if self.bits_remaining() < num_bits {
            return Err(BitExtractError::NotEnoughBits);
        }
        if num_bits == 0 {
            return Ok(Term::int(0));
        }

        let little = flags.resolved_little();

        // Read the raw value into a non-negative magnitude. For little-endian
        // fields the field's bytes are stored least-significant first, so we
        // re-order whole bytes; sub-byte fields (num_bits < 8) have no byte
        // ordering and the little flag is a no-op, matching OTP (the
        // `num_bits <= 8` path in erl_bits.c ignores BSF_LITTLE).
        let magnitude = if little && num_bits >= 8 {
            self.read_little_endian(num_bits)
        } else {
            self.read_big_endian(num_bits)
        };

        self.bit_pos += num_bits;

        // Apply sign extension if requested: if the top (sign) bit is set the
        // value is negative; subtract 2^num_bits.
        // OTP MAYBE_SIGN_EXTEND (`erl_bits.c:160`).
        let value = if flags.signed {
            let sign_bit = (&magnitude >> (num_bits - 1)) & NumBigInt::from(1u8);
            if sign_bit == NumBigInt::from(1u8) {
                magnitude - (NumBigInt::from(1u8) << num_bits)
            } else {
                magnitude
            }
        } else {
            magnitude
        };

        Ok(Term::bigint_or_int(value))
    }

    /// Read `num_bits` MSB-first as an unsigned big-endian magnitude.
    fn read_big_endian(&self, num_bits: usize) -> NumBigInt {
        let mut acc = NumBigInt::from(0u8);
        for i in 0..num_bits {
            let bit = self.bit_at(self.bit_pos + i);
            acc = (acc << 1) | NumBigInt::from(bit);
        }
        acc
    }

    /// Read `num_bits` interpreting the field's *bytes* in little-endian
    /// order. `num_bits` is a multiple of 8 in the common case, but BEAM also
    /// permits little-endian fields whose size is not a byte multiple; OTP
    /// copies the bits into a little-endian buffer then masks the most
    /// significant byte (`erl_bits.c:300-310`). DREAM reproduces that by
    /// reading each source byte MSB-first, treating the stream order as
    /// least-significant-byte first, with the trailing partial byte as the
    /// most significant.
    fn read_little_endian(&self, num_bits: usize) -> NumBigInt {
        let full_bytes = num_bits / 8;
        let rem_bits = num_bits % 8;

        let mut off = self.bit_pos;
        // Read whole bytes (MSB-first within each) in stream order; the first
        // byte read is the least significant in the little-endian value.
        let mut acc = NumBigInt::from(0u8);
        for k in 0..full_bytes {
            let mut b = 0u8;
            for _ in 0..8 {
                b = (b << 1) | (self.bit_at(off) as u8);
                off += 1;
            }
            acc += NumBigInt::from(b) << (8 * k);
        }
        // Trailing partial byte is the most-significant byte of the LE value.
        if rem_bits > 0 {
            let mut b = 0u8;
            for _ in 0..rem_bits {
                b = (b << 1) | (self.bit_at(off) as u8);
                off += 1;
            }
            acc += NumBigInt::from(b) << (8 * full_bytes);
        }
        acc
    }

    /// Extract a fixed-size sub-binary of `num_bits` bits and advance.
    ///
    /// OTP analogue: `erts_bs_get_binary_2` (`erl_bits.c:401`) builds a
    /// sub-bitstring referencing the same base. DREAM can only materialise a
    /// byte-aligned, whole-byte result into `Repr::Binary`; otherwise it
    /// returns [`BitExtractError::Unaligned`].
    pub fn get_binary(&mut self, num_bits: usize) -> Result<Term, BitExtractError> {
        if self.bits_remaining() < num_bits {
            return Err(BitExtractError::NotEnoughBits);
        }
        let bytes = self.slice_bytes(self.bit_pos, num_bits)?;
        self.bit_pos += num_bits;
        Ok(Term::binary(bytes))
    }

    /// Build a sub-binary from all remaining bits (`bs_get_tail`) and advance
    /// the position to the end.
    ///
    /// OTP analogue: `i_bs_get_tail` (`bs_instrs.tab`).
    pub fn get_tail(&mut self) -> Result<Term, BitExtractError> {
        let remaining = self.bits_remaining();
        let bytes = self.slice_bytes(self.bit_pos, remaining)?;
        self.bit_pos = self.bit_len;
        Ok(Term::binary(bytes))
    }

    /// Skip `num_bits` bits, advancing the position.
    ///
    /// OTP analogue: `i_bs_skip` (`bs_instrs.tab`).
    pub fn skip(&mut self, num_bits: usize) -> Result<(), BitExtractError> {
        if self.bits_remaining() < num_bits {
            return Err(BitExtractError::NotEnoughBits);
        }
        self.bit_pos += num_bits;
        Ok(())
    }

    /// Compare the next `num_bits` against a literal big-endian bit value.
    ///
    /// Used by the `=:=` bs_match command (`beam_disasm.erl:1474`
    /// `{'=:=',nil,Bits,Value}`): the matcher reads `Bits` bits and checks
    /// they equal `Value`. Advances the position on a successful compare;
    /// returns `Ok(false)` (no advance) on mismatch.
    pub fn match_eq(&mut self, num_bits: usize, value: i64) -> Result<bool, BitExtractError> {
        if self.bits_remaining() < num_bits {
            return Err(BitExtractError::NotEnoughBits);
        }
        let got = self.read_big_endian(num_bits);
        let expected = if value < 0 {
            // Two's-complement representation within num_bits.
            (NumBigInt::from(1u8) << num_bits) + NumBigInt::from(value)
        } else {
            NumBigInt::from(value)
        };
        if got == expected {
            self.bit_pos += num_bits;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Materialise `[start_bit, start_bit + num_bits)` as a byte vector.
    ///
    /// Returns [`BitExtractError::Unaligned`] when the slice is not
    /// byte-aligned (`start_bit % 8 != 0` or `num_bits % 8 != 0`), the only
    /// case DREAM's byte-granular `Repr::Binary` cannot represent.
    fn slice_bytes(&self, start_bit: usize, num_bits: usize) -> Result<Vec<u8>, BitExtractError> {
        if !start_bit.is_multiple_of(8) || !num_bits.is_multiple_of(8) {
            return Err(BitExtractError::Unaligned);
        }
        let start_byte = start_bit / 8;
        let num_bytes = num_bits / 8;
        Ok(self.base[start_byte..start_byte + num_bytes].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(bytes: &[u8]) -> BinaryMatchContext {
        BinaryMatchContext::from_bytes(Arc::from(bytes.to_vec()))
    }

    #[test]
    fn unsigned_big_endian_16() {
        // <<258:16>> = <<1, 2>>
        let mut c = ctx(&[0x01, 0x02]);
        let t = c.get_integer(16, FieldFlags::default()).unwrap();
        assert_eq!(t, Term::int(258));
        assert_eq!(c.bits_remaining(), 0);
    }

    #[test]
    fn unsigned_little_endian_16() {
        // <<258:16/little>> over bytes <<2, 1>> => 258
        let mut c = ctx(&[0x02, 0x01]);
        let f = FieldFlags {
            little: true,
            ..Default::default()
        };
        let t = c.get_integer(16, f).unwrap();
        assert_eq!(t, Term::int(258));
    }

    #[test]
    fn signed_negative_8() {
        // 0xFF as signed/8 = -1
        let mut c = ctx(&[0xFF]);
        let f = FieldFlags {
            signed: true,
            ..Default::default()
        };
        let t = c.get_integer(8, f).unwrap();
        assert_eq!(t, Term::int(-1));
    }

    #[test]
    fn unsigned_8_is_255() {
        let mut c = ctx(&[0xFF]);
        let t = c.get_integer(8, FieldFlags::default()).unwrap();
        assert_eq!(t, Term::int(255));
    }

    #[test]
    fn sub_byte_field_4bits() {
        // top nibble of 0xA5 = 0xA = 10
        let mut c = ctx(&[0xA5]);
        let hi = c.get_integer(4, FieldFlags::default()).unwrap();
        assert_eq!(hi, Term::int(0xA));
        let lo = c.get_integer(4, FieldFlags::default()).unwrap();
        assert_eq!(lo, Term::int(0x5));
    }

    #[test]
    fn signed_little_endian_16() {
        // 0xFFFE little-endian over bytes <<0xFE, 0xFF>> = 0xFFFE = -2 signed.
        let mut c = ctx(&[0xFE, 0xFF]);
        let f = FieldFlags {
            little: true,
            signed: true,
            ..Default::default()
        };
        let t = c.get_integer(16, f).unwrap();
        assert_eq!(t, Term::int(-2));
    }

    #[test]
    fn big_integer_exceeds_i64() {
        // 72 bits all 0xFF unsigned => 2^72 - 1, a bignum.
        let mut c = ctx(&[0xFF; 9]);
        let t = c.get_integer(72, FieldFlags::default()).unwrap();
        let expected = (NumBigInt::from(1u8) << 72u32) - NumBigInt::from(1u8);
        assert_eq!(t, Term::bigint_or_int(expected));
    }

    #[test]
    fn not_enough_bits() {
        let mut c = ctx(&[0x01]);
        assert_eq!(
            c.get_integer(16, FieldFlags::default()),
            Err(BitExtractError::NotEnoughBits)
        );
    }

    #[test]
    fn binary_extraction_byte_aligned() {
        let mut c = ctx(&[0xDE, 0xAD, 0xBE, 0xEF]);
        let b = c.get_binary(16).unwrap();
        assert_eq!(b, Term::binary(vec![0xDE, 0xAD]));
        let tail = c.get_tail().unwrap();
        assert_eq!(tail, Term::binary(vec![0xBE, 0xEF]));
    }

    #[test]
    fn binary_extraction_unaligned_errors() {
        let mut c = ctx(&[0xDE, 0xAD]);
        // consume 4 bits, then ask for a byte-binary: not byte-aligned.
        c.skip(4).unwrap();
        assert_eq!(c.get_binary(8), Err(BitExtractError::Unaligned));
    }

    #[test]
    fn match_eq_literal_prefix() {
        // prefix bytes 0x47 0x45 ("GE"), match 16-bit literal 0x4745.
        let mut c = ctx(&[0x47, 0x45, 0x99]);
        assert!(c.match_eq(16, 0x4745).unwrap());
        // remaining byte is 0x99
        let tail = c.get_tail().unwrap();
        assert_eq!(tail, Term::binary(vec![0x99]));
    }

    #[test]
    fn match_eq_mismatch_no_advance() {
        let mut c = ctx(&[0x47, 0x45]);
        assert!(!c.match_eq(16, 0x0000).unwrap());
        assert_eq!(c.bit_pos(), 0);
    }
}
