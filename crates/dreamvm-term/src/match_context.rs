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
//! The match context and the terms it produces are bit-granular. A fixed-size
//! extraction or tail that has a partial final byte returns a
//! `Repr::BitBinary` via [`crate::Term::bitstring`], the analogue of OTP's
//! `erts_bs_get_binary_2` building an `ErlSubBits` that references the same
//! base. A whole-byte-length result becomes a `Repr::Binary`, even when its
//! source view begins at an unaligned offset.
//!
//! Ordinary base bytes are shared via `Arc<[u8]>` so a match context and
//! aligned sub-binaries alias storage without per-field copies. A large
//! whole-byte value repacked from an unaligned offset keeps its original root
//! behind the private storage abstraction; later large extractions propagate
//! that owner while reading canonical bytes. The same cold path can retain one
//! exact native-resource binary lease without changing value operations. A
//! context can also be seeded *from* a sub-byte bitstring (re-matching a
//! `BitBinary` tail) via [`BinaryMatchContext::from_bitstring`].

use std::sync::Arc;

use num_bigint::{BigInt as NumBigInt, Sign};

use crate::Term;
use crate::binary_storage::BinaryStorage;
use crate::bit_binary::BitBinary;

/// Field flags for a binary-match segment.
///
/// Mirrors the `BSF_*` bits in OTP: `BSF_ALIGNED=1`, `BSF_LITTLE=2`,
/// `BSF_SIGNED=4`, `BSF_EXACT=8`, `BSF_NATIVE=16`. Only `little`, `signed`,
/// and `native` carry matching semantics; the rest are construction or
/// alignment hints.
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
/// OTP source: `erts_bs_start_match_3`, which builds an `ErlSubBits` with
/// `start`/`end` bit offsets over a shared base.
#[derive(Debug, Clone)]
pub struct BinaryMatchContext {
    /// The base bytes and retained root shared with derived values.
    base: BinaryStorage,
    /// Current bit offset into `base` (BEAM's `sb->start`).
    bit_pos: usize,
    /// Absolute end position (BEAM's `sb->end`). For a whole binary this is
    /// `base.len() * 8`; for a sub-bitstring it includes the starting offset.
    bit_end: usize,
}

/// Why a bit-extraction or sub-binary build could not be completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitExtractError {
    /// The context does not hold the requested number of bits. Maps to a
    /// match failure (branch to the `fail` label), exactly as OTP returns
    /// `THE_NON_VALUE` from `erts_bs_get_integer_2` when
    /// `sb->end - sb->start < num_bits`.
    NotEnoughBits,
    /// The bytes at the current position are not a valid UTF-8 encoding of a
    /// Unicode code point: the first byte's high bits do not name a sequence
    /// length, a continuation byte's top two bits are not `10`, the code
    /// point is overlong (e.g. `0xC0` lead byte, or `0xE0 < 0xA0`), it falls
    /// in the UTF-16 surrogate range (`0xD800..=0xDFFF`), or it exceeds
    /// `0x10FFFF`. Maps to a match failure at the call site (`bs_get_utf8`
    /// branches to its `fail` label), mirroring OTP's `THE_NON_VALUE` return
    /// from `erts_bs_get_utf8`.
    InvalidUtf8,
    /// `bs_get_float2` was asked for a field size that isn't a valid IEEE
    /// width (16, 32, or 64 bits, or 0). OTP returns `THE_NON_VALUE` from
    /// `erts_bs_get_float_2`, which is observed as a
    /// match failure at the call site.
    InvalidFloatSize,
    /// `bs_get_float2` decoded a non-finite value (NaN or +/-infinity). OTP's
    /// `erts_bs_get_float_2` runs `ERTS_FP_ERROR_THOROUGH(p, f.fd, return
    /// THE_NON_VALUE)` after decoding: a non-finite
    /// result returns `THE_NON_VALUE`, observed as a match failure (branch to
    /// the fail label) at the call site -- NOT an exception. So matching
    /// `<<F:N/float>>` against NaN / inf bytes fails the clause rather than
    /// binding the non-finite float.
    NonFiniteFloat,
}

/// An attempted binary-match cursor position outside its source view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitPositionError {
    /// Requested absolute bit position.
    pub requested: usize,
    /// Last valid absolute bit position for this context.
    pub end: usize,
}

impl std::fmt::Display for BitPositionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "bit position {} is past the end of the match context ({})",
            self.requested, self.end
        )
    }
}

impl std::error::Error for BitPositionError {}

impl BinaryMatchContext {
    /// Build a match context spanning the whole of `bytes`.
    ///
    /// OTP analogue: `erts_bs_start_match_3` initialises an `ErlSubBits` with
    /// `start = 0`, `end = NBITS(size)`.
    pub fn from_bytes(bytes: Arc<[u8]>) -> Self {
        let bit_end = bytes.len() * 8;
        BinaryMatchContext {
            base: BinaryStorage::ordinary(bytes),
            bit_pos: 0,
            bit_end,
        }
    }

    /// Build a match context over a byte-aligned window of shared backing.
    ///
    /// This is the whole-byte analogue of [`Self::from_bitstring`]. It keeps a
    /// large sub-binary's backing rooted while starting the cursor at the
    /// sub-binary's offset rather than copying or exposing that offset.
    pub(crate) fn from_byte_window(
        bytes: BinaryStorage,
        byte_offset: usize,
        byte_len: usize,
    ) -> Self {
        bytes.pin_legacy_writable();
        let bit_pos = byte_offset
            .checked_mul(8)
            .expect("validated binary byte offset must fit a bit position");
        let bit_len = byte_len
            .checked_mul(8)
            .expect("validated binary byte length must fit a bit length");
        BinaryMatchContext {
            base: bytes,
            bit_pos,
            bit_end: bit_pos
                .checked_add(bit_len)
                .expect("validated binary match window must not overflow"),
        }
    }

    /// Build a match context spanning a sub-byte bitstring (`BitBinary`).
    ///
    /// Re-matching a bitstring tail (`<<_:3, T/bitstring>>` then matching `T`)
    /// starts a fresh context whose cursor is seeded at the view's first
    /// significant bit and whose end is the view's last significant bit, both
    /// measured absolutely against the shared backing bytes. The private
    /// storage root is cloned, so later large extraction preserves
    /// OTP-visible ownership. Small extracted results still copy and release
    /// that root at the constructor boundary.
    ///
    /// OTP analogue: `erts_bs_start_match_3` over an existing `ErlSubBits`:
    /// `start = src->start`, `end = src->end`.
    pub fn from_bitstring(source: &BitBinary) -> Self {
        let bit_pos = source.bit_offset() as usize;
        let bit_end = bit_pos + source.bit_len() as usize;
        let base = source.storage();
        base.pin_legacy_writable();
        BinaryMatchContext {
            base,
            bit_pos,
            bit_end,
        }
    }

    /// Bits remaining between the current position and the end.
    #[inline]
    pub fn bits_remaining(&self) -> usize {
        self.bit_end - self.bit_pos
    }

    /// The current bit position (BEAM's `sb->start`).
    #[inline]
    pub fn bit_pos(&self) -> usize {
        self.bit_pos
    }

    /// The absolute end position (BEAM's `sb->end`).
    #[inline]
    pub fn end_bit_pos(&self) -> usize {
        self.bit_end
    }

    /// Set the current absolute bit position (used by `bs_set_position`).
    ///
    /// The end position is valid and represents an exhausted context.
    /// Positions past the end are rejected without changing the cursor.
    ///
    /// # Errors
    ///
    /// Returns [`BitPositionError`] if `pos` is past this context's end
    /// position; the cursor is left unchanged.
    #[inline]
    pub fn set_bit_pos(&mut self, pos: usize) -> Result<(), BitPositionError> {
        if pos > self.bit_end {
            return Err(BitPositionError {
                requested: pos,
                end: self.bit_end,
            });
        }
        self.bit_pos = pos;
        Ok(())
    }

    /// Read one big-endian bit at absolute bit index `idx` of the base.
    ///
    /// Bits are numbered MSB-first within each byte, matching BEAM's bit
    /// order (`erl_bits.c` always reads from the most significant bit down).
    #[inline]
    fn bit_at(&self, idx: usize) -> u64 {
        let byte = self.base.as_slice()[idx / 8];
        let shift = 7 - (idx % 8);
        ((byte >> shift) & 1) as u64
    }

    /// Extract `num_bits` as an integer term and advance the position.
    ///
    /// Implements the same numeric semantics as `erts_bs_get_integer_2`: bits
    /// are read MSB-first; big-endian assembles the
    /// most-significant byte first; little-endian reverses byte order; the
    /// `signed` flag applies two's-complement sign extension from the top
    /// bit. Results outside `i64` become `Repr::BigInt`, mirroring OTP's
    /// small-vs-bignum normalisation.
    ///
    /// `num_bits == 0` yields integer `0` (OTP `SMALL_ZERO`).
    ///
    /// Fields of at most 64 bits -- the overwhelmingly common case (protocol
    /// parsing, ETF, distribution) -- take a `u64`-register fast path
    /// (`get_integer_u64`) that avoids the per-bit `BigInt`
    /// accumulation entirely. Wider fields fall back to the arbitrary-precision
    /// path ([`Self::get_integer_bigint`]), which is also retained as the
    /// differential reference the fast path is validated against.
    ///
    /// # Errors
    ///
    /// Returns [`BitExtractError::NotEnoughBits`] if fewer than `num_bits`
    /// bits remain between the current position and the context's end.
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
        let term = if num_bits <= 64 {
            self.get_integer_u64(num_bits, flags)
        } else {
            self.get_integer_bigint(num_bits, flags)
        };
        self.bit_pos += num_bits;
        Ok(term)
    }

    /// The `u64`-register fast path for a `1..=64`-bit integer field. Reads the
    /// magnitude into a `u64` (no heap allocation), then applies sign extension
    /// and the small-vs-bignum normalisation in integer arithmetic. Produces a
    /// term byte-identical to [`Self::get_integer_bigint`] for every field this
    /// path handles (the `bit_field_extract_matches_reference` property test
    /// pins that across the whole offset/width/sign/endianness matrix).
    ///
    /// Does not advance `bit_pos`; the caller commits the position.
    fn get_integer_u64(&self, num_bits: usize, flags: FieldFlags) -> Term {
        debug_assert!((1..=64).contains(&num_bits));
        let little = flags.resolved_little();
        // Sub-byte fields (num_bits < 8) have no byte ordering, so the little
        // flag is a no-op and they take the big-endian reader -- exactly as the
        // BigInt path and OTP (the `num_bits <= 8` path in erl_bits.c ignores
        // BSF_LITTLE).
        let magnitude = if little && num_bits >= 8 {
            self.read_little_endian_u64(num_bits)
        } else {
            self.read_big_endian_u64(num_bits)
        };
        if flags.signed {
            // Sign-extend the `num_bits`-wide value to a full i64: hoist the
            // sign bit to bit 63, then arithmetic-shift back. Correct for the
            // whole 1..=64 range (shift is 0 at 64) and avoids the `1 <<
            // num_bits` overflow a subtract-2^n form would hit at num_bits 63.
            // OTP MAYBE_SIGN_EXTEND (`erl_bits.c:160`).
            let shift = 64 - num_bits;
            let value = ((magnitude << shift) as i64) >> shift;
            Term::int(value)
        } else if magnitude <= i64::MAX as u64 {
            // Fits i64 (always so for num_bits <= 63); Term::int boxes to a
            // bignum above the i61 immediate range, matching the BigInt path.
            Term::int(magnitude as i64)
        } else {
            // Only reachable at num_bits == 64 with the top bit set: the
            // unsigned value exceeds i64, so it must box as a bignum.
            Term::bigint_or_int(NumBigInt::from(magnitude))
        }
    }

    /// The arbitrary-precision integer-field path. It packs the field into
    /// canonical bytes and constructs one `BigInt`, avoiding incremental
    /// bignum shifts and additions. Handles fields wider than 64 bits and
    /// doubles as the differential reference for [`Self::get_integer_u64`]
    /// (the `bit_field_extract_matches_reference` property test).
    ///
    /// Does not advance `bit_pos`; the caller commits the position. Exposed
    /// (hidden) only for that in-workspace differential/benchmark use -- not
    /// part of the stable surface; production always enters via `get_integer`.
    #[doc(hidden)]
    pub fn get_integer_bigint(&self, num_bits: usize, flags: FieldFlags) -> Term {
        let little = flags.resolved_little();
        let magnitude = if little && num_bits >= 8 {
            self.read_little_endian(num_bits)
        } else {
            self.read_big_endian(num_bits)
        };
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
        Term::bigint_or_int(value)
    }

    /// Extract `num_bits` as an IEEE-754 float term and advance the position.
    ///
    /// Mirrors `erts_bs_get_float_2`:
    /// only `num_bits == 0`, `16`, `32`, or `64` is valid; other sizes return
    /// `Err(InvalidFloatSize)` and the caller branches to `fail`. Endianness
    /// is read from `flags`; the `signed` bit is ignored (floats carry their
    /// own sign).
    ///
    /// `num_bits == 0` yields `0.0` (the OTP fast path). Half-precision
    /// (binary16) is converted to `f64` by hand-decoding the IEEE-754
    /// sign/exponent/mantissa fields; the OTP source uses the same approach
    /// (`bin_to_double_16`).
    ///
    /// # Errors
    ///
    /// Returns [`BitExtractError::NotEnoughBits`] if fewer than `num_bits`
    /// bits remain. Returns [`BitExtractError::InvalidFloatSize`] if
    /// `num_bits` is not `0`, `16`, `32`, or `64`. Returns
    /// [`BitExtractError::NonFiniteFloat`] if the decoded value is NaN or
    /// +/-infinity, mirroring OTP's `erts_bs_get_float_2` match-failure (not
    /// exception) on a non-finite decode; the position is left unchanged in
    /// this case.
    pub fn get_float(
        &mut self,
        num_bits: usize,
        flags: FieldFlags,
    ) -> Result<Term, BitExtractError> {
        if self.bits_remaining() < num_bits {
            return Err(BitExtractError::NotEnoughBits);
        }
        if num_bits == 0 {
            return Ok(Term::from(0.0));
        }
        if num_bits != 16 && num_bits != 32 && num_bits != 64 {
            return Err(BitExtractError::InvalidFloatSize);
        }

        let little = flags.resolved_little();

        // A float field is 16/32/64 bits by construction, so the u64-register
        // readers apply directly -- no per-bit BigInt accumulation (the same
        // fast path bs_get_integer2 takes; the sizes here are all byte
        // multiples >= 8, so the little-endian reader's precondition holds).
        let bits: u64 = if little {
            self.read_little_endian_u64(num_bits)
        } else {
            self.read_big_endian_u64(num_bits)
        };

        self.bit_pos += num_bits;

        let value = match num_bits {
            16 => half_to_f64(bits as u16),
            32 => f32::from_bits(bits as u32) as f64,
            64 => f64::from_bits(bits),
            _ => unreachable!(),
        };

        // OTP's erts_bs_get_float_2 rejects a non-finite decoded value:
        // `ERTS_FP_ERROR_THOROUGH(p, f.fd, return THE_NON_VALUE)` (erl_bits.c
        // :574-592). THE_NON_VALUE is observed as a match failure at the call
        // site -- NOT an exception -- so matching `<<F:N/float>>` against NaN
        // or +/-inf bytes fails the clause. The position was already advanced
        // above; reverting keeps the commit-on-success discipline (a failed
        // match must leave the context untouched for an alternative clause).
        if !value.is_finite() {
            self.bit_pos -= num_bits;
            return Err(BitExtractError::NonFiniteFloat);
        }

        Ok(Term::from(value))
    }

    /// Read `num_bits` MSB-first as an unsigned big-endian magnitude.
    fn read_big_endian(&self, num_bits: usize) -> NumBigInt {
        if self.bit_pos.is_multiple_of(8) && num_bits.is_multiple_of(8) {
            let first = self.bit_pos / 8;
            let end = first + num_bits / 8;
            return NumBigInt::from_bytes_be(Sign::Plus, &self.base.as_slice()[first..end]);
        }

        let mut bytes = Vec::with_capacity(num_bits.div_ceil(8));
        let mut offset = self.bit_pos;
        let leading_bits = num_bits % 8;
        if leading_bits != 0 {
            bytes.push(self.read_stream_byte(offset, leading_bits));
            offset += leading_bits;
        }
        while offset < self.bit_pos + num_bits {
            bytes.push(self.read_stream_byte(offset, 8));
            offset += 8;
        }
        NumBigInt::from_bytes_be(Sign::Plus, &bytes)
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
        if self.bit_pos.is_multiple_of(8) && num_bits.is_multiple_of(8) {
            let first = self.bit_pos / 8;
            let end = first + num_bits / 8;
            return NumBigInt::from_bytes_le(Sign::Plus, &self.base.as_slice()[first..end]);
        }

        let full_bytes = num_bits / 8;
        let rem_bits = num_bits % 8;
        let mut off = self.bit_pos;
        let mut bytes = Vec::with_capacity(num_bits.div_ceil(8));
        for _ in 0..full_bytes {
            bytes.push(self.read_stream_byte(off, 8));
            off += 8;
        }
        if rem_bits > 0 {
            bytes.push(self.read_stream_byte(off, rem_bits));
        }
        NumBigInt::from_bytes_le(Sign::Plus, &bytes)
    }

    #[inline]
    fn read_stream_byte(&self, offset: usize, num_bits: usize) -> u8 {
        debug_assert!((1..=8).contains(&num_bits));
        let mut byte = 0u8;
        for bit in offset..offset + num_bits {
            byte = (byte << 1) | self.bit_at(bit) as u8;
        }
        byte
    }

    /// Read `num_bits` (`1..=64`) MSB-first as an unsigned big-endian magnitude
    /// into a `u64` register -- the fast-path analogue of [`read_big_endian`]
    /// without the per-bit `BigInt`. Gathers the byte range the field touches
    /// (at most nine bytes, when a 64-bit field straddles a byte boundary) into
    /// a `u128`, then shifts the field down and masks it. The intermediate
    /// `u128` holds up to 72 bits comfortably; the masked result is `<= 64`
    /// bits and fits the returned `u64`.
    ///
    /// [`read_big_endian`]: Self::read_big_endian
    fn read_big_endian_u64(&self, num_bits: usize) -> u64 {
        debug_assert!((1..=64).contains(&num_bits));
        let start = self.bit_pos;
        let end = start + num_bits;
        let first = start / 8;
        let last = (end - 1) / 8;
        let mut acc: u128 = 0;
        for b in first..=last {
            acc = (acc << 8) | self.base.as_slice()[b] as u128;
        }
        let total_bits = (last - first + 1) * 8;
        let lead = start - first * 8;
        let trailing = total_bits - lead - num_bits;
        let mask: u128 = if num_bits == 64 {
            u64::MAX as u128
        } else {
            (1u128 << num_bits) - 1
        };
        ((acc >> trailing) & mask) as u64
    }

    /// Read `num_bits` (`8..=64`) interpreting the field's *bytes* in
    /// little-endian order into a `u64` register -- the fast-path analogue of
    /// [`read_little_endian`] without the per-byte `BigInt`. Only called for
    /// `num_bits >= 8`; sub-byte fields have no byte ordering and take the
    /// big-endian reader, exactly as the slow path and OTP.
    ///
    /// [`read_little_endian`]: Self::read_little_endian
    fn read_little_endian_u64(&self, num_bits: usize) -> u64 {
        debug_assert!((8..=64).contains(&num_bits));
        let full_bytes = num_bits / 8;
        let rem_bits = num_bits % 8;
        let mut off = self.bit_pos;
        let mut acc: u64 = 0;
        // Whole bytes, least-significant first (stream order).
        for k in 0..full_bytes {
            acc |= (self.read_byte_msb(off) as u64) << (8 * k);
            off += 8;
        }
        // Trailing partial byte is the most-significant byte of the LE value.
        // Reached only when num_bits is not a byte multiple, so full_bytes <= 7
        // and the shift is at most 56 -- never the UB `<< 64`.
        if rem_bits > 0 {
            acc |= (self.read_partial_msb(off, rem_bits) as u64) << (8 * full_bytes);
        }
        acc
    }

    /// Read 8 bits MSB-first at absolute bit offset `bit_off`. Byte-aligned
    /// offsets read the backing byte directly; unaligned offsets assemble the
    /// byte bit-by-bit via [`bit_at`], mirroring the slow LE reader.
    ///
    /// [`bit_at`]: Self::bit_at
    #[inline]
    fn read_byte_msb(&self, bit_off: usize) -> u8 {
        if bit_off.is_multiple_of(8) {
            self.base.as_slice()[bit_off / 8]
        } else {
            let mut b = 0u8;
            for i in 0..8 {
                b = (b << 1) | (self.bit_at(bit_off + i) as u8);
            }
            b
        }
    }

    /// Read `count` (`< 8`) bits MSB-first at absolute bit offset `bit_off`
    /// into the low bits of the returned byte.
    #[inline]
    fn read_partial_msb(&self, bit_off: usize, count: usize) -> u8 {
        let mut b = 0u8;
        for i in 0..count {
            b = (b << 1) | (self.bit_at(bit_off + i) as u8);
        }
        b
    }

    /// Extract a fixed-size sub-binary of `num_bits` bits and advance.
    ///
    /// OTP analogue: `erts_bs_get_binary_2` builds a sub-bitstring referencing
    /// the same base. DREAM mirrors this via
    /// [`Term::bitstring`]: a byte-aligned, whole-byte result is demoted to the
    /// `Repr::Binary` fast path, a genuine sub-byte slice becomes a
    /// `Repr::BitBinary` view over the shared base.
    ///
    /// # Errors
    ///
    /// Returns [`BitExtractError::NotEnoughBits`] if fewer than `num_bits`
    /// bits remain between the current position and the context's end.
    pub fn get_binary(&mut self, num_bits: usize) -> Result<Term, BitExtractError> {
        if self.bits_remaining() < num_bits {
            return Err(BitExtractError::NotEnoughBits);
        }
        let term = self.slice_bits(self.bit_pos, num_bits);
        self.bit_pos += num_bits;
        Ok(term)
    }

    /// Build a sub-binary from all remaining bits (`bs_get_tail`) and advance
    /// the position to the end.
    ///
    /// OTP analogue: `i_bs_get_tail` (`bs_instrs.tab`). Returns a sub-byte
    /// `Repr::BitBinary` when the remaining bits are not a whole number of
    /// bytes, a `Repr::Binary` otherwise (via [`Term::bitstring`] demotion).
    ///
    /// # Errors
    ///
    /// Always succeeds today: every bit consumed is already known to remain
    /// in the context, so there is no bounds check that can fail. The
    /// `Result` return type exists for signature symmetry with the other
    /// bit-extraction methods ([`Self::get_binary`], [`Self::get_integer`],
    /// ...), all of which share [`BitExtractError`] as their failure type.
    pub fn get_tail(&mut self) -> Result<Term, BitExtractError> {
        let remaining = self.bits_remaining();
        let term = self.slice_bits(self.bit_pos, remaining);
        self.bit_pos = self.bit_end;
        Ok(term)
    }

    /// Build a sub-binary from all remaining bits WITHOUT advancing the
    /// position, mirroring OTP's `get_tail` `bs_match` command and the
    /// standalone `bs_get_tail` opcode (`erts_build_sub_bitstring` over
    /// `start..end`; `get_bs_get_tail_shared` in the JIT). Neither OTP form
    /// mutates the match context's `start` offset.
    ///
    /// This matters when a `bs_match` command list runs `get_tail` and the
    /// SAME match-context register is read again afterwards -- e.g. Elixir's
    /// `URI.unpercent/3`, whose `%XX` clause binds the tail and then continues
    /// reading the two hex bytes from the same context via a later
    /// `bs_get_integer2`. Advancing here would commit an end-of-binary
    /// position and make every follow-on read fail.
    pub fn tail_binary(&self) -> Term {
        let remaining = self.bits_remaining();
        self.slice_bits(self.bit_pos, remaining)
    }

    /// Extract one UTF-8-encoded Unicode code point and advance the position.
    ///
    /// OTP analogue: `erts_bs_get_utf8`, the body of the `i_bs_get_utf8`
    /// emulator op. Reads 1-4 bytes per RFC
    /// 3629, validating: the first byte names the sequence length (overlong
    /// lead bytes `0xC0`/`0xC1` and `0xF8..=0xFF` are rejected); each
    /// continuation byte's top two bits are `10`; multi-byte sequences are
    /// not overlong (`0xE0 < 0xA0`, `0xF0 < 0x90`); the result is not a
    /// UTF-16 surrogate (`0xD800..=0xDFFF`) and not above `0x10FFFF`.
    ///
    /// Returns the decoded code point as a `Term::int`.
    ///
    /// # Errors
    ///
    /// - [`BitExtractError::NotEnoughBits`] when fewer than `8 * sequence_len`
    ///   bits remain (including the initial 8-bit check before the lead byte
    ///   is examined).
    /// - [`BitExtractError::InvalidUtf8`] for any of the encoding validity
    ///   failures above.
    ///
    /// Both failure variants leave the position unchanged. Non-byte-aligned
    /// match contexts are supported -- each byte is assembled MSB-first via
    /// the underlying `bit_at`, mirroring OTP's `erts_align_utf8_bytes`.
    pub fn get_utf8(&mut self) -> Result<Term, BitExtractError> {
        let remaining = self.bits_remaining();
        if remaining < 8 {
            return Err(BitExtractError::NotEnoughBits);
        }
        let b0 = self.peek_byte(0);
        let (code_point, total_bits) = match utf8_trailing_bytes(b0) {
            0 => (b0 as u32, 8),
            1 => {
                if remaining < 16 {
                    return Err(BitExtractError::NotEnoughBits);
                }
                let a = self.peek_byte(1);
                if a & 0xC0 != 0x80 {
                    return Err(BitExtractError::InvalidUtf8);
                }
                // No further overlong check needed: utf8_trailing_bytes only
                // returns 1 for 0xC2..=0xDF, so the minimum code point is 0x80.
                let cp = ((b0 as u32) << 6) + a as u32 - 0x3080;
                (cp, 16)
            }
            2 => {
                if remaining < 24 {
                    return Err(BitExtractError::NotEnoughBits);
                }
                let a = self.peek_byte(1);
                let b = self.peek_byte(2);
                if (a & 0xC0) != 0x80 || (b & 0xC0) != 0x80 || (b0 == 0xE0 && a < 0xA0) {
                    return Err(BitExtractError::InvalidUtf8);
                }
                let cp = (((b0 as u32) << 6) + a as u32) << 6;
                let cp = cp + b as u32 - 0x000E_2080;
                if (0xD800..=0xDFFF).contains(&cp) {
                    return Err(BitExtractError::InvalidUtf8);
                }
                (cp, 24)
            }
            3 => {
                if remaining < 32 {
                    return Err(BitExtractError::NotEnoughBits);
                }
                let a = self.peek_byte(1);
                let b = self.peek_byte(2);
                let c = self.peek_byte(3);
                if (a & 0xC0) != 0x80
                    || (b & 0xC0) != 0x80
                    || (c & 0xC0) != 0x80
                    || (b0 == 0xF0 && a < 0x90)
                {
                    return Err(BitExtractError::InvalidUtf8);
                }
                let cp = ((((b0 as u32) << 6) + a as u32) << 6) + b as u32;
                let cp = (cp << 6) + c as u32 - 0x03C8_2080;
                if cp > 0x10FFFF {
                    return Err(BitExtractError::InvalidUtf8);
                }
                (cp, 32)
            }
            _ => return Err(BitExtractError::InvalidUtf8),
        };
        self.bit_pos += total_bits;
        Ok(Term::int(code_point as i64))
    }

    /// Extract one UTF-16-encoded Unicode code point and advance the position.
    ///
    /// OTP analogue: `erts_bs_get_utf16`, the body of the `i_bs_get_utf16`
    /// emulator op. Reads either one 16-bit
    /// code unit (BMP code point not in the surrogate range) or a surrogate
    /// pair (high `0xD800..=0xDBFF` followed by low `0xDC00..=0xDFFF`, joined
    /// to produce a supplementary code point in `0x10000..=0x10FFFF`).
    ///
    /// `flags.little` selects little-endian word order (per the BSF_LITTLE
    /// bit); the `signed` / `native` flags carry no meaning here -- `native`
    /// is resolved to a concrete LE/BE at the call site, and UTF-16 has no
    /// signed form.
    ///
    /// Returns the decoded code point as a `Term::int`.
    ///
    /// # Errors
    ///
    /// - [`BitExtractError::NotEnoughBits`] when fewer than 16 bits remain,
    ///   or when the first word is a high surrogate and fewer than 32 bits
    ///   total are available (mirrors OTP's two-step length check).
    /// - [`BitExtractError::InvalidUtf8`] -- reused for UTF-16 failures too,
    ///   since the call-site fail-branch path is identical -- for: an
    ///   isolated low surrogate as the first word (`0xDC00..=0xDFFF`); a
    ///   high surrogate not followed by a valid low surrogate.
    ///
    /// Both failure variants leave the position unchanged. Non-byte-aligned
    /// match contexts are supported via the same `peek_byte` helper used by
    /// `get_utf8` -- bytes are assembled MSB-first via `bit_at`.
    pub fn get_utf16(&mut self, flags: FieldFlags) -> Result<Term, BitExtractError> {
        let remaining = self.bits_remaining();
        if remaining < 16 {
            return Err(BitExtractError::NotEnoughBits);
        }
        let little = flags.resolved_little();

        let w1 = read_u16(self.peek_byte(0), self.peek_byte(1), little);

        // BMP code point (not in the surrogate range): single word.
        if !(0xD800..=0xDFFF).contains(&w1) {
            self.bit_pos += 16;
            return Ok(Term::int(w1 as i64));
        }
        // First word is a low surrogate (`0xDC00..=0xDFFF`) -- invalid as
        // the lead of a pair.
        if w1 > 0xDBFF {
            return Err(BitExtractError::InvalidUtf8);
        }
        // First word is a high surrogate; need a second 16-bit word.
        if remaining < 32 {
            return Err(BitExtractError::NotEnoughBits);
        }
        let w2 = read_u16(self.peek_byte(2), self.peek_byte(3), little);
        if !(0xDC00..=0xDFFF).contains(&w2) {
            return Err(BitExtractError::InvalidUtf8);
        }
        let cp = (((w1 as u32 & 0x3FF) << 10) | (w2 as u32 & 0x3FF)).wrapping_add(0x10000);
        self.bit_pos += 32;
        Ok(Term::int(cp as i64))
    }

    /// Extract one UTF-32-encoded Unicode code point and advance the position.
    ///
    /// OTP composes this from `bs_get_integer2 size=32` plus
    /// `i_bs_validate_unicode_retract` (`ops.tab:1296`): read 32 bits,
    /// validate the value names a Unicode code point, retract the position
    /// on a non-codepoint. DREAM collapses both halves into one method that
    /// reads, validates, and only advances on success -- the same
    /// commit-on-success discipline as `get_utf8` / `get_utf16`, just with
    /// no separate retract because we never speculatively advance.
    ///
    /// Validity per the OTP `validate_unicode_retract` body: non-negative,
    /// `<= 0x10FFFF`, and
    /// not in the UTF-16 surrogate range `0xD800..=0xDFFF`. `flags.little`
    /// (or `native` resolved to LE) selects little-endian byte order;
    /// big-endian otherwise. The `signed` flag has no meaning for UTF-32
    /// (the validate step would reject any negative value anyway), but is
    /// carried through `FieldFlags` for shape uniformity.
    ///
    /// # Errors
    ///
    /// - [`BitExtractError::NotEnoughBits`] when fewer than 32 bits remain.
    /// - [`BitExtractError::InvalidUtf8`] when the 32-bit value is out of
    ///   the valid Unicode range or names a surrogate code unit. (The name
    ///   is shared across the UTF-{8,16,32} family; the call-site
    ///   fail-branch path is identical.)
    pub fn get_utf32(&mut self, flags: FieldFlags) -> Result<Term, BitExtractError> {
        if self.bits_remaining() < 32 {
            return Err(BitExtractError::NotEnoughBits);
        }
        let little = flags.resolved_little();
        let b0 = self.peek_byte(0);
        let b1 = self.peek_byte(1);
        let b2 = self.peek_byte(2);
        let b3 = self.peek_byte(3);
        let raw = if little {
            u32::from(b0) | (u32::from(b1) << 8) | (u32::from(b2) << 16) | (u32::from(b3) << 24)
        } else {
            (u32::from(b0) << 24) | (u32::from(b1) << 16) | (u32::from(b2) << 8) | u32::from(b3)
        };
        if raw > 0x10FFFF || (0xD800..=0xDFFF).contains(&raw) {
            return Err(BitExtractError::InvalidUtf8);
        }
        self.bit_pos += 32;
        Ok(Term::int(raw as i64))
    }

    /// Read 8 bits MSB-first at `byte_offset` bytes past the current position,
    /// without advancing. Mirrors OTP's `erts_align_utf8_bytes` for the
    /// non-aligned case: each source bit is sampled in stream order.
    fn peek_byte(&self, byte_offset: usize) -> u8 {
        let base_bit = self.bit_pos + byte_offset * 8;
        let mut acc = 0u8;
        for i in 0..8 {
            acc = (acc << 1) | (self.bit_at(base_bit + i) as u8);
        }
        acc
    }

    /// Skip `num_bits` bits, advancing the position.
    ///
    /// OTP analogue: `i_bs_skip` (`bs_instrs.tab`).
    ///
    /// # Errors
    ///
    /// Returns [`BitExtractError::NotEnoughBits`] if fewer than `num_bits`
    /// bits remain; the position is left unchanged.
    pub fn skip(&mut self, num_bits: usize) -> Result<(), BitExtractError> {
        if self.bits_remaining() < num_bits {
            return Err(BitExtractError::NotEnoughBits);
        }
        self.bit_pos += num_bits;
        Ok(())
    }

    /// Compare the next `num_bits` against the leading `num_bits` of a
    /// literal byte buffer (MSB first per OTP's `bs_match_string` layout).
    ///
    /// Used by the `bs_match_string` opcode: the matcher reads `num_bits`
    /// bits from the match context and asserts they equal the leading
    /// `num_bits` of `string`. On match the position advances; on
    /// mismatch returns `Ok(false)` without advancing.
    ///
    /// `string`'s byte buffer is interpreted as the bit stream with the
    /// MSB of byte 0 first; for non-byte-aligned `num_bits` the lower
    /// `(8 - num_bits % 8)` bits of the last byte are ignored.
    ///
    /// # Errors
    ///
    /// Returns [`BitExtractError::NotEnoughBits`] if the context has fewer
    /// than `num_bits` bits remaining; the position is left unchanged. A
    /// content mismatch is not an error -- it returns `Ok(false)`.
    pub fn match_bytes(&mut self, num_bits: usize, string: &[u8]) -> Result<bool, BitExtractError> {
        if self.bits_remaining() < num_bits {
            return Err(BitExtractError::NotEnoughBits);
        }
        // Quick path: byte-aligned context position + byte-aligned num_bits
        // -> direct byte compare.
        if num_bits == 0 {
            return Ok(true);
        }
        let n_full_bytes = num_bits / 8;
        let trailing_bits = num_bits % 8;
        let start = self.bit_pos;
        if start.is_multiple_of(8) && trailing_bits == 0 && n_full_bytes <= string.len() {
            let off = start / 8;
            if self.base.as_slice()[off..off + n_full_bytes] == string[..n_full_bytes] {
                self.bit_pos += num_bits;
                return Ok(true);
            }
            return Ok(false);
        }
        // Slow path: compare up to 64 bits at a time through the u64 reader.
        let mut consumed = 0usize;
        let mut byte_idx = 0usize;
        let mut tmp_pos = start;
        while consumed < num_bits {
            let chunk = (num_bits - consumed).min(64);
            // Read `chunk` bits as an integer from the context.
            // We use a local pos shift so we can rewind on mismatch.
            // The match_context reader walks bit_pos; we temporarily set it.
            self.bit_pos = tmp_pos;
            let got = self.read_big_endian_u64(chunk);
            tmp_pos += chunk;
            // Build the expected integer from `string` bytes.
            let mut expected: u64 = 0;
            let mut bits_left = chunk;
            while bits_left > 0 {
                let take = bits_left.min(8);
                let byte = if byte_idx < string.len() {
                    string[byte_idx]
                } else {
                    0
                };
                let masked = if take == 8 {
                    byte as u64
                } else {
                    ((byte >> (8 - take)) & ((1u8 << take) - 1)) as u64
                };
                expected = (expected << take) | masked;
                bits_left -= take;
                // Full or partial, this source byte is consumed (a partial
                // take only happens at the chunk's final byte, so the loop
                // exits right after via `bits_left`).
                byte_idx += 1;
            }
            if got != expected {
                // Restore original position; no advance.
                self.bit_pos = start;
                return Ok(false);
            }
            consumed += chunk;
        }
        self.bit_pos = start + num_bits;
        Ok(true)
    }

    /// Compare the next `num_bits` against a literal big-endian bit value.
    ///
    /// Used by the `=:=` bs_match command (`beam_disasm.erl:1474`
    /// `{'=:=',nil,Bits,Value}`): the matcher reads `Bits` bits and checks
    /// they equal `Value`. Advances the position on a successful compare;
    /// returns `Ok(false)` (no advance) on mismatch.
    ///
    /// # Errors
    ///
    /// Returns [`BitExtractError::NotEnoughBits`] if fewer than `num_bits`
    /// bits remain; the position is left unchanged. A value mismatch is not
    /// an error -- it returns `Ok(false)`.
    pub fn match_eq(&mut self, num_bits: usize, value: i64) -> Result<bool, BitExtractError> {
        if self.bits_remaining() < num_bits {
            return Err(BitExtractError::NotEnoughBits);
        }
        let matched = if num_bits <= 64 {
            let got = if num_bits == 0 {
                0
            } else {
                self.read_big_endian_u64(num_bits)
            };
            Self::match_eq_expected_u64(num_bits, value) == Some(got)
        } else {
            let got = self.read_big_endian(num_bits);
            let expected = if value < 0 {
                // Two's-complement representation within num_bits.
                (NumBigInt::from(1u8) << num_bits) + NumBigInt::from(value)
            } else {
                NumBigInt::from(value)
            };
            got == expected
        };
        if matched {
            self.bit_pos += num_bits;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    #[inline]
    fn match_eq_expected_u64(num_bits: usize, value: i64) -> Option<u64> {
        debug_assert!(num_bits <= 64);
        let expected = if value < 0 {
            (1i128 << num_bits) + i128::from(value)
        } else {
            i128::from(value)
        };
        u64::try_from(expected).ok()
    }

    /// Build a bitstring term viewing `[start_bit, start_bit + num_bits)` of
    /// the shared base.
    ///
    /// The base storage is cloned so [`Term::bitstring`] can apply OTP's
    /// extraction rule: results through 512 bits copy into right-sized
    /// storage, while larger results retain the original root. Whole-byte
    /// results still canonicalize to binaries.
    ///
    /// OTP analogue: `erts_bs_get_binary_2` (`erl_bits.c:401`) passing the
    /// current `BinRef` window to `erts_build_sub_bitstring`, which chooses
    /// heap bits or retained sub-bits at the 512-bit boundary.
    fn slice_bits(&self, start_bit: usize, num_bits: usize) -> Term {
        Term::try_extracted_bitstring_with_storage(
            self.base.clone(),
            start_bit as u64,
            num_bits as u64,
        )
        .expect("binary match slice must remain within its validated backing")
    }
}

/// Convert an IEEE-754 binary16 (half-precision) bit pattern to `f64`.
///
/// binary16 layout (most significant bit first): 1 sign bit, 5 exponent bits
/// (bias 15), 10 mantissa bits. Subnormals, infinities, and NaN handled the
/// same way OTP does in `bin_to_double_16` (`erts/emulator/beam/erl_bits.c`).
fn half_to_f64(bits: u16) -> f64 {
    let sign = (bits >> 15) & 0x1;
    let exp = (bits >> 10) & 0x1F;
    let mant = (bits & 0x3FF) as u64;

    let sign_f = if sign == 1 { -1.0_f64 } else { 1.0_f64 };

    if exp == 0 {
        // Zero or subnormal: value = (-1)^sign * 2^-14 * (mant / 2^10).
        if mant == 0 {
            return sign_f * 0.0;
        }
        return sign_f * (mant as f64) * 2.0_f64.powi(-24);
    }
    if exp == 0x1F {
        // Infinity or NaN.
        if mant == 0 {
            return sign_f * f64::INFINITY;
        }
        return f64::NAN;
    }
    // Normal: value = (-1)^sign * 2^(exp - 15) * (1 + mant / 2^10).
    let mantissa = 1.0_f64 + (mant as f64) / 1024.0;
    sign_f * mantissa * 2.0_f64.powi(exp as i32 - 15)
}

/// Compose a 16-bit value from two source bytes by endianness.
fn read_u16(b0: u8, b1: u8, little: bool) -> u16 {
    if little {
        u16::from(b0) | (u16::from(b1) << 8)
    } else {
        (u16::from(b0) << 8) | u16::from(b1)
    }
}

/// The number of trailing bytes in a UTF-8 sequence whose first byte is `b`,
/// per RFC 3629. Returns `9` for any byte that cannot validly start a
/// sequence (continuation bytes `0x80..=0xBF`, overlong leads `0xC0`/`0xC1`,
/// and out-of-range `0xF8..=0xFF`). Matches the lookup table in OTP's
/// `erts_bs_get_utf8` (`erts/emulator/beam/erl_bits.c:2126`).
fn utf8_trailing_bytes(b: u8) -> u8 {
    match b {
        0x00..=0x7F => 0,
        0xC2..=0xDF => 1,
        0xE0..=0xEF => 2,
        0xF0..=0xF7 => 3,
        _ => 9,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(bytes: &[u8]) -> BinaryMatchContext {
        BinaryMatchContext::from_bytes(Arc::from(bytes.to_vec()))
    }

    #[test]
    fn cursor_rejects_positions_past_the_end_without_moving() {
        let mut c = ctx(&[0xFF]);
        c.set_bit_pos(4).expect("position is in bounds");

        assert_eq!(
            c.set_bit_pos(9),
            Err(BitPositionError {
                requested: 9,
                end: 8
            })
        );
        assert_eq!(c.bit_pos(), 4);
        assert_eq!(c.bits_remaining(), 4);
    }

    #[test]
    fn cursor_accepts_the_exhausted_end_position() {
        let mut c = ctx(&[0xFF]);
        c.set_bit_pos(8).expect("end position is valid");
        assert_eq!(c.bits_remaining(), 0);
    }

    fn pack_bits(bytes: &[u8], start_bit: usize, num_bits: usize) -> Vec<u8> {
        let mut out = vec![0u8; num_bits.div_ceil(8)];
        for i in 0..num_bits {
            let src = start_bit + i;
            let bit = (bytes[src / 8] >> (7 - (src % 8))) & 1;
            out[i / 8] |= bit << (7 - (i % 8));
        }
        out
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

    /// The u64 fast path must produce the byte-identical term the
    /// arbitrary-precision reference produces, for EVERY combination of bit
    /// offset (0..16, covering every byte-straddle class), field width
    /// (1..=64, covering the sub-byte / byte-multiple / 63 / 64 boundaries),
    /// signedness, and endianness, over payloads that stress the sign bit
    /// (all-ones, MSB-set), alternating bit patterns, zero, and a mixed run.
    /// This is the differential guard for the whole `<=64`-bit dispatch.
    #[test]
    fn bit_field_extract_matches_reference() {
        let payloads: Vec<Vec<u8>> = vec![
            vec![0xFF; 16],
            vec![0x00; 16],
            vec![0xAA; 16],
            vec![0x55; 16],
            vec![
                0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x23, 0x45, 0x67, 0x89, 0xAB,
                0xCD, 0xEF,
            ],
            vec![
                0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0, 0x0F, 0xED, 0xCB, 0xA9, 0x87, 0x65,
                0x43, 0x21,
            ],
        ];
        for payload in &payloads {
            let base: Arc<[u8]> = Arc::from(payload.clone());
            let bit_len = payload.len() * 8;
            for offset in 0..16usize {
                for width in 1..=64usize {
                    if offset + width > bit_len {
                        continue;
                    }
                    for &signed in &[false, true] {
                        for &little in &[false, true] {
                            let flags = FieldFlags {
                                little,
                                signed,
                                native: false,
                            };
                            let mut c = BinaryMatchContext::from_bytes(Arc::clone(&base));
                            c.set_bit_pos(offset).expect("generated offset is valid");
                            let fast = c.get_integer_u64(width, flags);
                            let slow = c.get_integer_bigint(width, flags);
                            assert_eq!(
                                fast, slow,
                                "offset {offset} width {width} signed {signed} little {little}"
                            );
                            // The dispatcher returns the same value and commits
                            // the position by exactly `width` bits.
                            let via = c.get_integer(width, flags).unwrap();
                            assert_eq!(via, slow);
                            assert_eq!(c.bit_pos(), offset + width);
                        }
                    }
                }
            }
        }
    }

    /// The two boundary terms the fast path must box as bignums, spelled out:
    /// an unsigned 64-bit field with the top bit set exceeds i64, and a value
    /// above the i61 immediate range boxes even when it fits i64. Both must
    /// equal the arbitrary-precision reference exactly.
    #[test]
    fn bit_field_extract_64bit_boundary_terms() {
        // Unsigned 64: 0xFFFF... = 2^64 - 1, a bignum.
        let mut c = ctx(&[0xFF; 8]);
        let got = c.get_integer(64, FieldFlags::default()).unwrap();
        let want = (NumBigInt::from(1u8) << 64u32) - NumBigInt::from(1u8);
        assert_eq!(got, Term::bigint_or_int(want));
        assert!(got.is_bigint(), "2^64-1 must be a bignum");

        // Signed 64: 0xFFFF... = -1.
        let mut c = ctx(&[0xFF; 8]);
        let f = FieldFlags {
            signed: true,
            ..Default::default()
        };
        assert_eq!(c.get_integer(64, f).unwrap(), Term::int(-1));

        // Unsigned 62: 0x3FFF... just above the i61 immediate max (2^60-1) but
        // below i64::MAX -- Term::int must still box it as a bignum.
        let mut c = ctx(&[0xFF; 8]);
        let got = c.get_integer(62, FieldFlags::default()).unwrap();
        let want = (NumBigInt::from(1u8) << 62u32) - NumBigInt::from(1u8);
        assert_eq!(got, Term::bigint_or_int(want));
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
    fn byte_length_extraction_at_unaligned_offset_is_binary() {
        // Binary-ness is a property of the value's bit length, not its hidden
        // offset into shared backing storage. OTP materializes this as <<234>>.
        let mut c = ctx(&[0xDE, 0xAD]);
        c.skip(4).unwrap();
        let term = c.get_binary(8).unwrap();
        // Bits 4..12 of 0xDE,0xAD = low nibble of DE (0xE) then high nibble of
        // AD (0xA) = 0xEA.
        assert!(term.is_binary());
        assert_eq!(term.as_binary(), Some(&[0xEA][..]));
        assert_eq!(c.bits_remaining(), 4);
    }

    #[test]
    fn sub_byte_tail_returns_bitstring() {
        // <<_:3, T/bitstring>> over a single byte: the 5-bit tail is sub-byte.
        let mut c = ctx(&[0b101_01101]);
        c.skip(3).unwrap();
        let term = c.get_tail().unwrap();
        let bb = term.as_bit_binary().expect("5-bit tail is a BitBinary");
        assert_eq!(bb.bit_len(), 5);
        let (bytes, tail_bits) = bb.to_canonical_bytes();
        // The 5 significant bits 0b01101 packed MSB-first into one byte's top
        // bits: 0b01101_000 = 0x68.
        assert_eq!(bytes, vec![0x68]);
        assert_eq!(tail_bits, 5);
    }

    #[test]
    fn from_bitstring_round_trips_a_subbyte_tail() {
        // Bind a sub-byte tail, then re-seed a context from it and read the
        // bits back as an integer.
        let mut c = ctx(&[0b001_10110]);
        c.skip(3).unwrap();
        let tail = c.get_tail().unwrap();
        let bb = tail.as_bit_binary().expect("5-bit tail is a BitBinary");
        let mut c2 = BinaryMatchContext::from_bitstring(bb);
        assert_eq!(c2.bits_remaining(), 5);
        let v = c2.get_integer(5, FieldFlags::default()).unwrap();
        // The 5 tail bits 0b10110 = 22.
        assert_eq!(v, Term::int(0b10110));
        assert_eq!(c2.bits_remaining(), 0);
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

    #[test]
    fn match_eq_64_bit_all_ones_uses_unsigned_magnitude() {
        let mut c = ctx(&[0xFF; 8]);
        assert!(c.match_eq(64, -1).unwrap());
        assert_eq!(c.bit_pos(), 64);
    }

    #[test]
    fn match_eq_unaligned_64_bit_all_ones() {
        let mut bytes = [0xFF; 9];
        bytes[0] = 0x7F;
        let mut c = ctx(&bytes);
        c.skip(1).unwrap();
        assert!(c.match_eq(64, -1).unwrap());
        assert_eq!(c.bit_pos(), 65);
    }

    #[test]
    fn match_bytes_unaligned_multi_chunk_compare() {
        let bytes = [0xA5, 0x5A, 0xC3, 0x3C, 0xF0, 0x0F, 0x96, 0x69, 0x81, 0x18];
        let expected = pack_bits(&bytes, 3, 70);

        let mut c = ctx(&bytes);
        c.skip(3).unwrap();
        assert!(c.match_bytes(70, &expected).unwrap());
        assert_eq!(c.bit_pos(), 73);

        let mut mismatched = expected;
        mismatched[4] ^= 0x08;
        let mut c = ctx(&bytes);
        c.skip(3).unwrap();
        assert!(!c.match_bytes(70, &mismatched).unwrap());
        assert_eq!(c.bit_pos(), 3);
    }

    // -----------------------------------------------------------------------
    // get_utf8 -- one decoded code point per call, advancing by the encoded
    // length. Covers the four length classes, the malformed-sequence cases
    // OTP rejects, and the byte-unaligned context.
    // -----------------------------------------------------------------------

    #[test]
    fn get_utf8_ascii_one_byte() {
        // 'A' = U+0041 = 0x41 -- ASCII, single-byte encoding.
        let mut c = ctx(&[0x41]);
        let cp = c.get_utf8().unwrap();
        assert_eq!(cp, Term::int(0x41));
        assert_eq!(c.bit_pos(), 8);
    }

    #[test]
    fn get_utf8_two_byte() {
        // 'ä' = U+00E4 = 0xC3 0xA4.
        let mut c = ctx(&[0xC3, 0xA4]);
        let cp = c.get_utf8().unwrap();
        assert_eq!(cp, Term::int(0x00E4));
        assert_eq!(c.bit_pos(), 16);
    }

    #[test]
    fn get_utf8_three_byte() {
        // '猫' (U+732B) = 0xE7 0x8C 0xAB.
        let mut c = ctx(&[0xE7, 0x8C, 0xAB]);
        let cp = c.get_utf8().unwrap();
        assert_eq!(cp, Term::int(0x732B));
        assert_eq!(c.bit_pos(), 24);
    }

    #[test]
    fn get_utf8_four_byte() {
        // 'GRINNING FACE' U+1F600 = 0xF0 0x9F 0x98 0x80.
        let mut c = ctx(&[0xF0, 0x9F, 0x98, 0x80]);
        let cp = c.get_utf8().unwrap();
        assert_eq!(cp, Term::int(0x1F600));
        assert_eq!(c.bit_pos(), 32);
    }

    #[test]
    fn get_utf8_consecutive_advances_position() {
        // "Ä!" = 0xC3 0x84 0x21 ; should decode U+00C4 then U+0021.
        let mut c = ctx(&[0xC3, 0x84, 0x21]);
        assert_eq!(c.get_utf8().unwrap(), Term::int(0x00C4));
        assert_eq!(c.get_utf8().unwrap(), Term::int(0x0021));
        assert_eq!(c.bits_remaining(), 0);
    }

    #[test]
    fn get_utf8_truncated_returns_not_enough_bits() {
        // Lead byte announces a 2-byte sequence but the buffer is one byte.
        let mut c = ctx(&[0xC3]);
        assert_eq!(c.get_utf8(), Err(BitExtractError::NotEnoughBits));
        assert_eq!(c.bit_pos(), 0, "failure must leave the position unchanged");
    }

    #[test]
    fn get_utf8_lone_continuation_byte() {
        // 0x80 is a continuation byte; not a valid first byte.
        let mut c = ctx(&[0x80]);
        assert_eq!(c.get_utf8(), Err(BitExtractError::InvalidUtf8));
        assert_eq!(c.bit_pos(), 0);
    }

    #[test]
    fn get_utf8_overlong_lead_byte() {
        // 0xC0 / 0xC1 would encode an ASCII code point in two bytes -- overlong.
        let mut c = ctx(&[0xC0, 0xAF]);
        assert_eq!(c.get_utf8(), Err(BitExtractError::InvalidUtf8));
    }

    #[test]
    fn get_utf8_overlong_three_byte() {
        // 0xE0 with second byte < 0xA0 is the overlong path that
        // erts_bs_get_utf8 specifically guards against.
        let mut c = ctx(&[0xE0, 0x80, 0xAF]);
        assert_eq!(c.get_utf8(), Err(BitExtractError::InvalidUtf8));
    }

    #[test]
    fn get_utf8_surrogate_rejected() {
        // U+D800 high surrogate would encode as 0xED 0xA0 0x80.
        let mut c = ctx(&[0xED, 0xA0, 0x80]);
        assert_eq!(c.get_utf8(), Err(BitExtractError::InvalidUtf8));
    }

    #[test]
    fn get_utf8_beyond_max_code_point_rejected() {
        // 0xF4 0x90 0x80 0x80 would decode to U+110000 -- one past the max.
        let mut c = ctx(&[0xF4, 0x90, 0x80, 0x80]);
        assert_eq!(c.get_utf8(), Err(BitExtractError::InvalidUtf8));
    }

    #[test]
    fn get_utf8_bad_continuation_byte() {
        // Lead 0xC3 wants a continuation byte 0x80..=0xBF; 0x41 ('A') is not.
        let mut c = ctx(&[0xC3, 0x41]);
        assert_eq!(c.get_utf8(), Err(BitExtractError::InvalidUtf8));
    }

    // -----------------------------------------------------------------------
    // get_utf16 -- BMP / surrogate-pair / endianness / malformed shapes.
    // -----------------------------------------------------------------------

    #[test]
    fn get_utf16_bmp_big_endian() {
        // 'A' = U+0041 -> BE bytes 0x00 0x41.
        let mut c = ctx(&[0x00, 0x41]);
        let cp = c.get_utf16(FieldFlags::default()).unwrap();
        assert_eq!(cp, Term::int(0x0041));
        assert_eq!(c.bit_pos(), 16);
    }

    #[test]
    fn get_utf16_bmp_little_endian() {
        // 'A' = U+0041 -> LE bytes 0x41 0x00.
        let mut c = ctx(&[0x41, 0x00]);
        let f = FieldFlags {
            little: true,
            ..Default::default()
        };
        let cp = c.get_utf16(f).unwrap();
        assert_eq!(cp, Term::int(0x0041));
    }

    #[test]
    fn get_utf16_surrogate_pair() {
        // U+1F600 -- high D83D, low DE00 (BE).
        let mut c = ctx(&[0xD8, 0x3D, 0xDE, 0x00]);
        let cp = c.get_utf16(FieldFlags::default()).unwrap();
        assert_eq!(cp, Term::int(0x1F600));
        assert_eq!(c.bit_pos(), 32);
    }

    #[test]
    fn get_utf16_surrogate_pair_little_endian() {
        // U+1F600 in little-endian: 3D D8 00 DE.
        let mut c = ctx(&[0x3D, 0xD8, 0x00, 0xDE]);
        let f = FieldFlags {
            little: true,
            ..Default::default()
        };
        let cp = c.get_utf16(f).unwrap();
        assert_eq!(cp, Term::int(0x1F600));
    }

    #[test]
    fn get_utf16_lone_low_surrogate_invalid() {
        // 0xDC00 alone is a low surrogate without a preceding high one.
        let mut c = ctx(&[0xDC, 0x00]);
        assert_eq!(
            c.get_utf16(FieldFlags::default()),
            Err(BitExtractError::InvalidUtf8)
        );
        assert_eq!(c.bit_pos(), 0);
    }

    #[test]
    fn get_utf16_high_surrogate_without_low_invalid() {
        // 0xD83D followed by a BMP character (not a low surrogate) is invalid.
        let mut c = ctx(&[0xD8, 0x3D, 0x00, 0x41]);
        assert_eq!(
            c.get_utf16(FieldFlags::default()),
            Err(BitExtractError::InvalidUtf8)
        );
        assert_eq!(c.bit_pos(), 0);
    }

    #[test]
    fn get_utf16_high_surrogate_truncated() {
        // 0xD83D with no second word.
        let mut c = ctx(&[0xD8, 0x3D]);
        assert_eq!(
            c.get_utf16(FieldFlags::default()),
            Err(BitExtractError::NotEnoughBits)
        );
    }

    #[test]
    fn get_utf16_truncated_first_word() {
        // Only one byte: cannot even attempt the first word.
        let mut c = ctx(&[0xD8]);
        assert_eq!(
            c.get_utf16(FieldFlags::default()),
            Err(BitExtractError::NotEnoughBits)
        );
    }

    #[test]
    fn get_utf16_non_byte_aligned_context() {
        // After skipping 4 bits, bytes 0x?0 0x41 align to a U+0041 read.
        // Pack the source bytes so bits 4..20 spell 0x0041:
        //   nibble-aligned LE: top nibble of first byte is junk, then 0x00 0x41
        //   shifted into 0x00 0x41 at bit offset 4 -- bytes 0x00 0x04 0x10.
        let mut c = ctx(&[0x00, 0x04, 0x10]);
        c.skip(4).unwrap();
        let cp = c.get_utf16(FieldFlags::default()).unwrap();
        assert_eq!(cp, Term::int(0x0041));
        assert_eq!(c.bit_pos(), 4 + 16);
    }

    #[test]
    fn get_utf8_non_byte_aligned_context() {
        // Skip 4 bits so the next byte spans two source bytes -- exercises
        // peek_byte's bit_at assembly. Bytes 0xC3 0xA4 shifted right by 4
        // bits look like leading nibble 0xX, then 0xC3 0xA4 with the
        // trailing nibble. We build a buffer where, after 4 bits skipped,
        // the next 16 bits assemble to 0xC3 0xA4 -- pack 0x0C 0x3A 0x40.
        let mut c = ctx(&[0x0C, 0x3A, 0x40]);
        c.skip(4).unwrap();
        let cp = c.get_utf8().unwrap();
        assert_eq!(cp, Term::int(0x00E4));
        assert_eq!(c.bit_pos(), 4 + 16);
    }

    // -----------------------------------------------------------------------
    // get_utf32 -- a single 32-bit code unit, validated as a Unicode code
    // point, BE/LE per `flags.little`/`native`.
    // -----------------------------------------------------------------------

    #[test]
    fn get_utf32_bmp_big_endian() {
        // U+0041 BE = 00 00 00 41.
        let mut c = ctx(&[0x00, 0x00, 0x00, 0x41]);
        let cp = c.get_utf32(FieldFlags::default()).unwrap();
        assert_eq!(cp, Term::int(0x0041));
        assert_eq!(c.bit_pos(), 32);
    }

    #[test]
    fn get_utf32_bmp_little_endian() {
        // U+0041 LE = 41 00 00 00.
        let mut c = ctx(&[0x41, 0x00, 0x00, 0x00]);
        let f = FieldFlags {
            little: true,
            ..Default::default()
        };
        let cp = c.get_utf32(f).unwrap();
        assert_eq!(cp, Term::int(0x0041));
    }

    #[test]
    fn get_utf32_supplementary_code_point() {
        // U+1F600 BE = 00 01 F6 00.
        let mut c = ctx(&[0x00, 0x01, 0xF6, 0x00]);
        let cp = c.get_utf32(FieldFlags::default()).unwrap();
        assert_eq!(cp, Term::int(0x1F600));
    }

    #[test]
    fn get_utf32_max_code_point() {
        // U+10FFFF -- the highest valid code point.
        let mut c = ctx(&[0x00, 0x10, 0xFF, 0xFF]);
        let cp = c.get_utf32(FieldFlags::default()).unwrap();
        assert_eq!(cp, Term::int(0x10FFFF));
    }

    #[test]
    fn get_utf32_above_max_rejected() {
        // 0x00110000 -- one past the max.
        let mut c = ctx(&[0x00, 0x11, 0x00, 0x00]);
        assert_eq!(
            c.get_utf32(FieldFlags::default()),
            Err(BitExtractError::InvalidUtf8)
        );
        assert_eq!(c.bit_pos(), 0, "failure must leave the position unchanged");
    }

    #[test]
    fn get_utf32_surrogate_rejected() {
        // U+D800 -- the start of the high-surrogate range.
        let mut c = ctx(&[0x00, 0x00, 0xD8, 0x00]);
        assert_eq!(
            c.get_utf32(FieldFlags::default()),
            Err(BitExtractError::InvalidUtf8)
        );
    }

    #[test]
    fn get_utf32_truncated_returns_not_enough_bits() {
        // Three bytes -- not even a full 32-bit code unit.
        let mut c = ctx(&[0x00, 0x00, 0x00]);
        assert_eq!(
            c.get_utf32(FieldFlags::default()),
            Err(BitExtractError::NotEnoughBits)
        );
    }

    /// `bs_get_float2` recovers a big-endian IEEE-754 double exactly.
    #[test]
    fn get_float_64_big_endian_roundtrip() {
        let v: f64 = std::f64::consts::PI;
        let bytes = v.to_be_bytes();
        let mut c = ctx(&bytes);
        let term = c.get_float(64, FieldFlags::default()).expect("ok");
        // Round-trip via Term -> f64 by extracting bit pattern from the
        // formatted display would be brittle; the public surface gives us
        // the Term back, so compare via to_bits round-trip.
        let recovered: f64 = term.try_into().expect("float");
        assert_eq!(recovered.to_bits(), v.to_bits());
    }

    /// Little-endian byte order is honoured.
    #[test]
    fn get_float_64_little_endian_roundtrip() {
        let v: f64 = -123.456;
        let bytes = v.to_le_bytes();
        let mut c = ctx(&bytes);
        let flags = FieldFlags {
            little: true,
            ..FieldFlags::default()
        };
        let term = c.get_float(64, flags).expect("ok");
        let recovered: f64 = term.try_into().expect("float");
        assert_eq!(recovered.to_bits(), v.to_bits());
    }

    /// Single-precision -- promoted to f64 losslessly.
    #[test]
    fn get_float_32_big_endian() {
        let v: f32 = 1.5_f32;
        let bytes = v.to_be_bytes();
        let mut c = ctx(&bytes);
        let term = c.get_float(32, FieldFlags::default()).expect("ok");
        let recovered: f64 = term.try_into().expect("float");
        assert_eq!(recovered, v as f64);
    }

    /// Half-precision -- bit-decomposed to f64. Spot-check 1.0 and -2.0
    /// (canonical IEEE-754 binary16 patterns) and zero.
    #[test]
    fn get_float_16_normal_values() {
        // binary16 1.0: sign=0, exp=01111 (15, the bias), mant=0 -> 0x3C00.
        let mut c = ctx(&[0x3C, 0x00]);
        let term = c.get_float(16, FieldFlags::default()).expect("ok");
        let recovered: f64 = term.try_into().expect("float");
        assert_eq!(recovered, 1.0);

        // binary16 -2.0: sign=1, exp=10000 (16), mant=0 -> 0xC000.
        let mut c = ctx(&[0xC0, 0x00]);
        let term = c.get_float(16, FieldFlags::default()).expect("ok");
        let recovered: f64 = term.try_into().expect("float");
        assert_eq!(recovered, -2.0);

        // binary16 +0.0: all zeros.
        let mut c = ctx(&[0x00, 0x00]);
        let term = c.get_float(16, FieldFlags::default()).expect("ok");
        let recovered: f64 = term.try_into().expect("float");
        assert_eq!(recovered, 0.0);
    }

    /// `num_bits == 0` yields `0.0` (OTP fast path).
    #[test]
    fn get_float_zero_size_yields_zero() {
        let mut c = ctx(&[0x42, 0x43]);
        let term = c.get_float(0, FieldFlags::default()).expect("ok");
        let recovered: f64 = term.try_into().expect("float");
        assert_eq!(recovered, 0.0);
        // Position must not have advanced.
        assert_eq!(c.bits_remaining(), 16);
    }

    /// Invalid bit count rejects with `InvalidFloatSize`.
    #[test]
    fn get_float_invalid_size_rejects() {
        let mut c = ctx(&[0; 16]);
        assert_eq!(
            c.get_float(24, FieldFlags::default()),
            Err(BitExtractError::InvalidFloatSize)
        );
    }

    /// Truncated input branches via `NotEnoughBits`.
    #[test]
    fn get_float_truncated_returns_not_enough_bits() {
        let mut c = ctx(&[0x40, 0x09]); // 16 bits, request 64.
        assert_eq!(
            c.get_float(64, FieldFlags::default()),
            Err(BitExtractError::NotEnoughBits)
        );
    }

    /// A non-finite decode (NaN / +/-inf) is rejected as a match failure, not
    /// bound. OTP's `erts_bs_get_float_2` runs `ERTS_FP_ERROR_THOROUGH` after
    /// decoding and returns `THE_NON_VALUE` for a non-finite result
    /// (`erl_bits.c:574-592`), so `<<F:N/float>>` fails the clause on NaN/inf.
    /// The position must be left unchanged so an alternative clause can match.
    #[test]
    fn get_float_non_finite_is_match_failure() {
        // f64 NaN (0x7FF8...), +inf (0x7FF0...), -inf (0xFFF0...).
        for bytes in [
            [0x7F, 0xF8, 0, 0, 0, 0, 0, 0], // NaN
            [0x7F, 0xF0, 0, 0, 0, 0, 0, 0], // +inf
            [0xFF, 0xF0, 0, 0, 0, 0, 0, 0], // -inf
        ] {
            let mut c = ctx(&bytes);
            assert_eq!(
                c.get_float(64, FieldFlags::default()),
                Err(BitExtractError::NonFiniteFloat),
                "f64 non-finite {bytes:?} must fail the match"
            );
            assert_eq!(c.bit_pos(), 0, "a failed float match leaves the position");
        }
        // f32 +inf = 0x7F800000.
        let mut c = ctx(&[0x7F, 0x80, 0, 0]);
        assert_eq!(
            c.get_float(32, FieldFlags::default()),
            Err(BitExtractError::NonFiniteFloat)
        );
        assert_eq!(c.bit_pos(), 0);
        // f16 NaN = 0x7E00, +inf = 0x7C00.
        for bytes in [[0x7E, 0x00], [0x7C, 0x00]] {
            let mut c = ctx(&bytes);
            assert_eq!(
                c.get_float(16, FieldFlags::default()),
                Err(BitExtractError::NonFiniteFloat),
                "f16 non-finite {bytes:?} must fail the match"
            );
            assert_eq!(c.bit_pos(), 0);
        }
        // A finite value still binds (regression guard for the happy path).
        let mut c = ctx(&[0x3C, 0x00]); // f16 1.0
        let t = c
            .get_float(16, FieldFlags::default())
            .expect("finite binds");
        let v: f64 = t.try_into().expect("float");
        assert_eq!(v, 1.0);
        assert_eq!(c.bit_pos(), 16);
    }

    #[test]
    fn tail_binary_does_not_advance_position() {
        // OTP's `get_tail` builds the tail from `start..end` without moving
        // `start`. `tail_binary` must mirror that: position unchanged, and the
        // result is the whole remaining slice.
        let mut c = ctx(b"%20b");
        // Peel the leading '%' as Elixir's URI.unpercent does.
        assert_eq!(
            c.get_integer(8, FieldFlags::default()).unwrap(),
            Term::int(37)
        );
        let pos_before = c.bit_pos();
        let tail = c.tail_binary();
        assert_eq!(tail, Term::binary(b"20b".to_vec()));
        assert_eq!(
            c.bit_pos(),
            pos_before,
            "tail_binary must not advance the match-context position"
        );
        // The exact URI.unpercent shape: after binding the tail, the SAME
        // context continues reading the two hex bytes. With a non-advancing
        // tail_binary these reads succeed; the advancing get_tail would have
        // left the position at end-of-binary and both reads would fail.
        assert_eq!(
            c.get_integer(8, FieldFlags::default()).unwrap(),
            Term::int(0x32)
        ); // '2'
        assert_eq!(
            c.get_integer(8, FieldFlags::default()).unwrap(),
            Term::int(0x30)
        ); // '0'
        assert_eq!(c.tail_binary(), Term::binary(b"b".to_vec()));
    }

    #[test]
    fn get_tail_still_advances_to_end() {
        // The advancing `get_tail` (used by the standalone bs_get_tail opcode
        // on an independent owned context) keeps its end-consuming semantics.
        let mut c = ctx(&[1, 2, 3]);
        assert_eq!(
            c.get_integer(8, FieldFlags::default()).unwrap(),
            Term::int(1)
        );
        let tail = c.get_tail().unwrap();
        assert_eq!(tail, Term::binary(vec![2, 3]));
        assert_eq!(c.bits_remaining(), 0);
    }
}
