//! Binary construction: the bit-granular builder behind `bs_create_bin`.
//!
//! BEAM binary construction assembles a binary segment by segment, each
//! segment contributing a field of bits (an integer of N bits, a whole
//! binary, a UTF codepoint, a float, a literal string, or an appended
//! bitstring). OTP performs this in `erl_bits.c` (`erts_bs_put_integer`,
//! `erts_new_bs_put_binary`, `erts_bs_put_utf8`, ...). DREAM mirrors it with
//! [`BinaryBuilder`]: a growable bit buffer that each segment pushes into.
//!
//! # Bit-granular accumulation, byte-granular result
//!
//! Unlike the *match* side (A1), which reads from an externally-owned binary
//! and so is constrained by the byte-granular `Repr::Binary`, the construct
//! side owns its buffer. It can therefore accumulate sub-byte fields exactly
//! as BEAM does -- a 1-bit flag here, a 7-bit length there -- packing them
//! MSB-first across byte boundaries. This is what WebSocket frame-header
//! construction (`<<Fin:1, Op:4, Mask:1, Len:7, ...>>`) needs.
//!
//! The *result* is still subject to `Repr::Binary`'s byte granularity: when
//! the accumulated length is a whole number of bytes the builder produces a
//! `Term::binary`. When it is not (a genuine sub-byte bitstring like
//! `<<1:1>>`), [`BinaryBuilder::finish`] returns [`BuildError::Unaligned`].
//! This is the same deferral A1 documented for sub-byte *match* results: the
//! bit-level bitstring `Repr` lands with the GC binary rework. The common
//! acceptance-path shapes (HTTP responses, JSON, WS headers whose fields sum
//! to a byte multiple) are all byte-aligned and unaffected.
//!
//! OTP source: `erts/emulator/beam/erl_bits.c` (`erts_bs_put_integer:1019`,
//! `erts_new_bs_put_binary:1209`, `erts_bs_put_utf8:1330`,
//! `erts_bs_put_utf16:1378`, `erts_bs_put_float`).

use num_bigint::{BigInt as NumBigInt, Sign};

use crate::{Repr, Term};

/// Why a binary-construction segment or the final result could not be built.
///
/// `Badarg` maps to an `error:badarg` exception (a segment value of the wrong
/// type, a bad UTF codepoint, a negative size). `SystemLimit` maps to
/// `error:system_limit` (a size that exceeds what a binary can hold).
/// `Unaligned` is the documented deferral: a non-byte-aligned bitstring
/// result that `Repr::Binary` cannot represent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildError {
    /// The segment value had the wrong type, the size was negative, or a
    /// UTF codepoint was out of range. OTP raises `error:badarg`.
    Badarg,
    /// The requested size exceeds the maximum a binary can hold. OTP raises
    /// `error:system_limit` (`erl_bits.c` `ERTS_SYS_BUILD_BINARY` checks).
    SystemLimit,
    /// The accumulated result is not a whole number of bytes, so it cannot be
    /// represented by DREAM's byte-granular `Repr::Binary`. Tracked as a
    /// deferral pending the bit-level bitstring representation (the GC binary
    /// rework); see the module docs.
    Unaligned,
}

/// Endianness for an integer/float/utf16/utf32 construction segment.
///
/// Resolved from the segment's `BSF_*` flags. `signed` does not affect
/// construction (two's-complement bit layout is identical), so it is not
/// carried here -- matching OTP, where the compiler drops the `signed` flag
/// from `bs_create_bin` segments (`beam_ssa_codegen.erl` `bs_args`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BuildFlags {
    /// Little-endian byte order (otherwise big-endian). `BSF_LITTLE`.
    pub little: bool,
    /// Native endianness. `BSF_NATIVE`. Resolved to the host byte order.
    pub native: bool,
}

impl BuildFlags {
    /// Resolve `native` to a concrete `little` value using the host byte
    /// order. Matches `erl_bits.c`, which dispatches on `BIG_ENDIAN` for
    /// native fields.
    fn resolved_little(self) -> bool {
        if self.native {
            cfg!(target_endian = "little")
        } else {
            self.little
        }
    }
}

/// An upper bound on a single binary's size, in bits. BEAM caps binaries far
/// below `usize::MAX`; we use a generous-but-finite bound so an absurd size
/// operand raises `system_limit` rather than attempting a huge allocation.
///
/// OTP's limit is `ERTS_UWORD_MAX / 8` bits effectively; we use 2^48 bits
/// (32 TiB), comfortably larger than any real acceptance-path binary and
/// small enough that the multiply cannot overflow `usize` on 64-bit.
const MAX_BITS: u64 = 1 << 48;

/// A growable bit buffer that binary-construction segments push into.
///
/// Bits are stored MSB-first within each byte, matching BEAM's bit order.
/// `bit_len` is the number of significant bits; the final partial byte (if
/// `bit_len % 8 != 0`) holds its bits in the high positions with the low
/// positions zero until more bits arrive.
#[derive(Debug, Clone, Default)]
pub struct BinaryBuilder {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BinaryBuilder {
    /// A new, empty builder.
    pub fn new() -> Self {
        BinaryBuilder::default()
    }

    /// A builder pre-seeded with `prefix`'s bytes, for the `append` segment
    /// (`<<Acc/binary, ...>>`). The prefix must be byte-aligned (it always is
    /// -- it comes from an existing `Repr::Binary`).
    pub fn from_prefix(prefix: &[u8]) -> Self {
        BinaryBuilder {
            bytes: prefix.to_vec(),
            bit_len: prefix.len() * 8,
        }
    }

    /// The number of significant bits accumulated so far.
    #[inline]
    pub fn bit_len(&self) -> usize {
        self.bit_len
    }

    /// Append a single bit (the low bit of `bit`) MSB-first.
    #[inline]
    fn push_bit(&mut self, bit: u8) {
        let byte_idx = self.bit_len / 8;
        let shift = 7 - (self.bit_len % 8);
        if byte_idx == self.bytes.len() {
            self.bytes.push(0);
        }
        self.bytes[byte_idx] |= (bit & 1) << shift;
        self.bit_len += 1;
    }

    /// Push the low `num_bits` of `magnitude` MSB-first (big-endian field).
    fn push_big_endian(&mut self, magnitude: &NumBigInt, num_bits: usize) {
        // Emit from the most significant requested bit down. The caller has
        // already reduced `magnitude` modulo 2^num_bits.
        for i in (0..num_bits).rev() {
            let bit = u8::from(magnitude.bit(i as u64));
            self.push_bit(bit);
        }
    }

    /// Push `num_bits` of `magnitude` with the field's *bytes* in
    /// little-endian order. `num_bits` need not be a byte multiple; OTP lays
    /// out whole bytes least-significant first, with the trailing partial byte
    /// as the most significant (`erl_bits.c` little-endian put path).
    fn push_little_endian(&mut self, magnitude: &NumBigInt, num_bits: usize) {
        let full_bytes = num_bits / 8;
        let rem_bits = num_bits % 8;
        // Least-significant byte first.
        for k in 0..full_bytes {
            let byte = byte_at(magnitude, k);
            self.push_byte_msb_first(byte, 8);
        }
        if rem_bits > 0 {
            let byte = byte_at(magnitude, full_bytes);
            self.push_byte_msb_first(byte, rem_bits);
        }
    }

    /// Push the top `count` bits (count <= 8) of `byte`, MSB-first.
    fn push_byte_msb_first(&mut self, byte: u8, count: usize) {
        for i in (0..count).rev() {
            self.push_bit((byte >> i) & 1);
        }
    }

    /// Append an integer segment: the low `num_bits` of `value`'s two's
    /// complement, in the requested byte order. `value` must be an integer
    /// term (`Int` or `BigInt`); anything else raises [`BuildError::Badarg`].
    ///
    /// OTP source: `erts/emulator/beam/erl_bits.c` `erts_bs_put_integer:1019`.
    /// The value is masked to `num_bits` and laid out MSB-first (big) or with
    /// bytes reversed (little); negative values use two's complement, so a
    /// negative `value` and the equivalent unsigned value produce identical
    /// bits, exactly as BEAM does.
    pub fn push_integer(
        &mut self,
        value: &Term,
        num_bits: usize,
        flags: BuildFlags,
    ) -> Result<(), BuildError> {
        let raw = integer_value(value).ok_or(BuildError::Badarg)?;
        self.check_capacity(num_bits as u64)?;
        if num_bits == 0 {
            return Ok(());
        }
        // Reduce to the unsigned magnitude modulo 2^num_bits (two's complement
        // for negatives): ((v % 2^n) + 2^n) % 2^n.
        let modulus = NumBigInt::from(1u8) << num_bits;
        let mut magnitude = &raw % &modulus;
        if magnitude.sign() == Sign::Minus {
            magnitude += &modulus;
        }
        if flags.resolved_little() && num_bits >= 8 {
            self.push_little_endian(&magnitude, num_bits);
        } else {
            self.push_big_endian(&magnitude, num_bits);
        }
        Ok(())
    }

    /// Append a whole binary segment's bytes. The source must be a binary
    /// term; `size_bits` is `None` for the `all` case (the whole binary) or
    /// `Some(n)` for a fixed `n`-bit prefix.
    ///
    /// OTP source: `erts/emulator/beam/erl_bits.c` `erts_new_bs_put_binary`.
    pub fn push_binary(
        &mut self,
        value: &Term,
        size_bits: Option<usize>,
    ) -> Result<(), BuildError> {
        let bytes = match &value.0 {
            Repr::Binary(b) => b.as_slice(),
            _ => return Err(BuildError::Badarg),
        };
        let avail_bits = bytes.len() * 8;
        let take_bits = match size_bits {
            None => avail_bits,
            Some(n) => {
                if n > avail_bits {
                    // Requesting more bits than the source holds: badarg, as
                    // OTP's put_binary length check fails.
                    return Err(BuildError::Badarg);
                }
                n
            }
        };
        self.check_capacity(take_bits as u64)?;
        // Fast path: byte-aligned destination + whole-byte source slice.
        if self.bit_len.is_multiple_of(8) && take_bits.is_multiple_of(8) {
            let n = take_bits / 8;
            self.bytes.extend_from_slice(&bytes[..n]);
            self.bit_len += take_bits;
            return Ok(());
        }
        // Slow path: copy bit by bit (sub-byte source or unaligned dest).
        for i in 0..take_bits {
            let byte = bytes[i / 8];
            let bit = (byte >> (7 - (i % 8))) & 1;
            self.push_bit(bit);
        }
        Ok(())
    }

    /// Append a UTF-8 encoded codepoint. The value must be an integer that is
    /// a valid Unicode codepoint.
    ///
    /// OTP source: `erts/emulator/beam/erl_bits.c` `erts_bs_put_utf8:1330`.
    pub fn push_utf8(&mut self, value: &Term) -> Result<(), BuildError> {
        let cp = codepoint(value)?;
        let mut buf = [0u8; 4];
        let s = cp.encode_utf8(&mut buf);
        self.push_binary(&Term::binary(s.as_bytes().to_vec()), None)
    }

    /// Append a UTF-16 encoded codepoint in the requested byte order.
    ///
    /// OTP source: `erts/emulator/beam/erl_bits.c` `erts_bs_put_utf16:1378`.
    pub fn push_utf16(&mut self, value: &Term, flags: BuildFlags) -> Result<(), BuildError> {
        let cp = codepoint(value)?;
        let little = flags.resolved_little();
        let mut units = [0u16; 2];
        let encoded = cp.encode_utf16(&mut units);
        let mut bytes = Vec::with_capacity(encoded.len() * 2);
        for &unit in encoded.iter() {
            if little {
                bytes.extend_from_slice(&unit.to_le_bytes());
            } else {
                bytes.extend_from_slice(&unit.to_be_bytes());
            }
        }
        self.push_binary(&Term::binary(bytes), None)
    }

    /// Append a UTF-32 encoded codepoint (a single 32-bit code unit) in the
    /// requested byte order.
    ///
    /// OTP source: `erts/emulator/beam/erl_bits.c` UTF-32 put path (the
    /// 32-bit sibling of `erts_bs_put_utf16`).
    pub fn push_utf32(&mut self, value: &Term, flags: BuildFlags) -> Result<(), BuildError> {
        let cp = codepoint(value)?;
        let little = flags.resolved_little();
        let word = cp as u32;
        let bytes = if little {
            word.to_le_bytes()
        } else {
            word.to_be_bytes()
        };
        self.push_binary(&Term::binary(bytes.to_vec()), None)
    }

    /// Append an IEEE-754 float segment of `num_bits` bits (16, 32, or 64).
    /// The value may be a float or an integer (BEAM coerces integers).
    ///
    /// OTP source: `erts/emulator/beam/erl_bits.c` `erts_bs_put_float`.
    pub fn push_float(
        &mut self,
        value: &Term,
        num_bits: usize,
        flags: BuildFlags,
    ) -> Result<(), BuildError> {
        let f = match &value.0 {
            Repr::Float(v) => *v,
            Repr::Int(n) => *n as f64,
            Repr::BigInt(n) => bigint_to_f64(n),
            _ => return Err(BuildError::Badarg),
        };
        let little = flags.resolved_little();
        let bytes: Vec<u8> = match num_bits {
            64 => {
                if little {
                    f.to_le_bytes().to_vec()
                } else {
                    f.to_be_bytes().to_vec()
                }
            }
            32 => {
                let f32v = f as f32;
                if little {
                    f32v.to_le_bytes().to_vec()
                } else {
                    f32v.to_be_bytes().to_vec()
                }
            }
            16 => {
                // 16-bit (half) float: encode via the bit pattern. BEAM
                // supports `Float:16`; we convert f64 -> f16 bits manually.
                let bits = f64_to_f16_bits(f);
                if little {
                    bits.to_le_bytes().to_vec()
                } else {
                    bits.to_be_bytes().to_vec()
                }
            }
            _ => return Err(BuildError::Badarg),
        };
        self.push_binary(&Term::binary(bytes), None)
    }

    /// Append a literal string segment's raw bytes (the `string` segment type,
    /// from a string literal like `<<"hello">>`). Always byte-aligned input.
    ///
    /// OTP source: `erts/emulator/beam/erl_bits.c` `erts_bs_put_string`.
    pub fn push_string(&mut self, bytes: &[u8]) -> Result<(), BuildError> {
        self.push_binary(&Term::binary(bytes.to_vec()), None)
    }

    /// Reject a cumulative or per-segment size that exceeds [`MAX_BITS`].
    fn check_capacity(&self, add_bits: u64) -> Result<(), BuildError> {
        let total = (self.bit_len as u64)
            .checked_add(add_bits)
            .ok_or(BuildError::SystemLimit)?;
        if total > MAX_BITS {
            return Err(BuildError::SystemLimit);
        }
        Ok(())
    }

    /// Finish construction, producing a binary term.
    ///
    /// Returns [`BuildError::Unaligned`] if the accumulated length is not a
    /// whole number of bytes -- the sub-byte bitstring result `Repr::Binary`
    /// cannot represent (a documented deferral; see the module docs).
    pub fn finish(self) -> Result<Term, BuildError> {
        if !self.bit_len.is_multiple_of(8) {
            return Err(BuildError::Unaligned);
        }
        Ok(Term::binary(self.bytes))
    }
}

/// Extract an integer term's value as a `BigInt`, or `None` for a non-integer.
fn integer_value(value: &Term) -> Option<NumBigInt> {
    match &value.0 {
        Repr::Int(n) => Some(NumBigInt::from(*n)),
        Repr::BigInt(n) => Some(n.clone()),
        _ => None,
    }
}

/// The `k`-th least-significant byte of a non-negative `magnitude`.
fn byte_at(magnitude: &NumBigInt, k: usize) -> u8 {
    let shifted = magnitude >> (8 * k);
    (&shifted & NumBigInt::from(0xFFu16))
        .iter_u32_digits()
        .next()
        .map(|d| d as u8)
        .unwrap_or(0)
}

/// Validate and extract a Unicode codepoint from an integer term.
///
/// OTP rejects values > 0x10FFFF and the surrogate range 0xD800..=0xDFFF for
/// utf8/utf16/utf32 construction (`erl_bits.c` `erts_bs_put_utf8` validates
/// via `0x10FFFF` and surrogate checks). `char::from_u32` enforces both.
fn codepoint(value: &Term) -> Result<char, BuildError> {
    let n = match &value.0 {
        Repr::Int(n) => *n,
        _ => return Err(BuildError::Badarg),
    };
    u32::try_from(n)
        .ok()
        .and_then(char::from_u32)
        .ok_or(BuildError::Badarg)
}

/// Lossy conversion of a `BigInt` to `f64` for integer-in-float-segment.
fn bigint_to_f64(n: &NumBigInt) -> f64 {
    // f64 has 53 bits of mantissa; very large bignums lose precision, which
    // matches BEAM coercing an integer into a float field.
    n.to_string().parse::<f64>().unwrap_or(f64::INFINITY)
}

/// Convert an `f64` to its IEEE-754 binary16 (half-precision) bit pattern.
///
/// Round-toward-zero on the mantissa; saturates to inf on overflow and
/// flushes to the smallest subnormal / zero on underflow.
///
/// KNOWN DIVERGENCE from OTP: BEAM uses round-to-nearest, ties-to-even for
/// `Float:16` construction (`erts/emulator/beam/erl_bits.c` f32_to_f16),
/// so this truncating round produces different bytes for values not exactly
/// representable in binary16 (e.g. `1.0006` -> OTP `<<60,1>>`, here
/// `<<60,0>>`). The `Float:16` field is off the v0.5 acceptance path (which
/// uses 32/64-bit floats only); the round-to-nearest-even fix plus a
/// differential oracle entry are tracked in the Z3 oracle pass. This must
/// be corrected before any `Float:16` consumer ships.
fn f64_to_f16_bits(value: f64) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 48) & 0x8000) as u16;
    let exp = ((bits >> 52) & 0x7FF) as i64;
    let mantissa = bits & 0x000F_FFFF_FFFF_FFFF;

    if exp == 0x7FF {
        // Inf / NaN.
        let frac16 = if mantissa != 0 { 0x0200 } else { 0 };
        return sign | 0x7C00 | frac16;
    }
    // Unbias f64 (1023), rebias f16 (15).
    let half_exp = (exp - 1023) + 15;
    if half_exp >= 0x1F {
        // Overflow -> inf.
        return sign | 0x7C00;
    }
    if half_exp <= 0 {
        // Subnormal or zero.
        if half_exp < -10 {
            return sign;
        }
        let mant = (mantissa | 0x0010_0000_0000_0000) >> (1 - half_exp + 42);
        return sign | mant as u16;
    }
    let mant = (mantissa >> 42) as u16;
    sign | ((half_exp as u16) << 10) | mant
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_big_endian_16() {
        // <<258:16>> = <<1, 2>>
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(258), 16, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![1, 2]));
    }

    #[test]
    fn integer_little_endian_16() {
        // <<258:16/little>> = <<2, 1>>
        let mut b = BinaryBuilder::new();
        b.push_integer(
            &Term::int(258),
            16,
            BuildFlags {
                little: true,
                native: false,
            },
        )
        .unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![2, 1]));
    }

    #[test]
    fn integer_negative_truncates_twos_complement() {
        // <<-1:8>> = <<255>>
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(-1), 8, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![255]));
    }

    #[test]
    fn integer_overflow_wraps() {
        // <<256:8>> = <<0>> (256 mod 256)
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(256), 8, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![0]));
    }

    #[test]
    fn integer_non_integer_value_is_badarg() {
        let mut b = BinaryBuilder::new();
        assert_eq!(
            b.push_integer(&Term::nil(), 8, BuildFlags::default()),
            Err(BuildError::Badarg)
        );
    }

    #[test]
    fn binary_all_appends_bytes() {
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(7), 8, BuildFlags::default())
            .unwrap();
        b.push_binary(&Term::binary(vec![0xAA, 0xBB]), None)
            .unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![7, 0xAA, 0xBB]));
    }

    #[test]
    fn binary_fixed_prefix() {
        // take 8 bits (1 byte) of a 2-byte binary.
        let mut b = BinaryBuilder::new();
        b.push_binary(&Term::binary(vec![0xDE, 0xAD]), Some(8))
            .unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![0xDE]));
    }

    #[test]
    fn binary_fixed_more_than_available_is_badarg() {
        let mut b = BinaryBuilder::new();
        assert_eq!(
            b.push_binary(&Term::binary(vec![0xDE]), Some(16)),
            Err(BuildError::Badarg)
        );
    }

    #[test]
    fn ws_frame_header_byte_aligned() {
        // <<Fin:1, 0:3, Op:4, Mask:1, Len:7>> with Fin=1, Op=1, Mask=0, Len=5.
        // bits: 1 000 0001 0 0000101 = 1000_0001 0000_0101 = <<0x81, 0x05>>.
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(1), 1, BuildFlags::default())
            .unwrap();
        b.push_integer(&Term::int(0), 3, BuildFlags::default())
            .unwrap();
        b.push_integer(&Term::int(1), 4, BuildFlags::default())
            .unwrap();
        b.push_integer(&Term::int(0), 1, BuildFlags::default())
            .unwrap();
        b.push_integer(&Term::int(5), 7, BuildFlags::default())
            .unwrap();
        assert_eq!(b.bit_len(), 16);
        assert_eq!(b.finish().unwrap(), Term::binary(vec![0x81, 0x05]));
    }

    #[test]
    fn sub_byte_result_is_unaligned() {
        // <<1:1>> -- a single bit cannot be a byte-granular binary.
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::int(1), 1, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish(), Err(BuildError::Unaligned));
    }

    #[test]
    fn utf8_multibyte() {
        // <<16#20AC/utf8>> (euro sign) = <<0xE2, 0x82, 0xAC>>.
        let mut b = BinaryBuilder::new();
        b.push_utf8(&Term::int(0x20AC)).unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![0xE2, 0x82, 0xAC]));
    }

    #[test]
    fn utf8_invalid_codepoint_is_badarg() {
        let mut b = BinaryBuilder::new();
        assert_eq!(b.push_utf8(&Term::int(0x110000)), Err(BuildError::Badarg));
    }

    #[test]
    fn utf16_big_endian() {
        // <<16#20AC/utf16>> = <<0x20, 0xAC>>.
        let mut b = BinaryBuilder::new();
        b.push_utf16(&Term::int(0x20AC), BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![0x20, 0xAC]));
    }

    #[test]
    fn utf32_little_endian() {
        // <<16#41/utf32-little>> = <<0x41, 0, 0, 0>>.
        let mut b = BinaryBuilder::new();
        b.push_utf32(
            &Term::int(0x41),
            BuildFlags {
                little: true,
                native: false,
            },
        )
        .unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![0x41, 0, 0, 0]));
    }

    #[test]
    fn float_64_big_endian() {
        // <<1.0:64/float>> = the IEEE-754 big-endian bytes of 1.0.
        let mut b = BinaryBuilder::new();
        b.push_float(&Term(Repr::Float(1.0)), 64, BuildFlags::default())
            .unwrap();
        assert_eq!(
            b.finish().unwrap(),
            Term::binary(1.0f64.to_be_bytes().to_vec())
        );
    }

    #[test]
    fn float_from_integer_value() {
        let mut b = BinaryBuilder::new();
        b.push_float(&Term::int(2), 64, BuildFlags::default())
            .unwrap();
        assert_eq!(
            b.finish().unwrap(),
            Term::binary(2.0f64.to_be_bytes().to_vec())
        );
    }

    #[test]
    fn append_prefix_then_segment() {
        // <<Acc/binary, 8:8>> with Acc = <<1,2>>.
        let mut b = BinaryBuilder::from_prefix(&[1, 2]);
        b.push_integer(&Term::int(8), 8, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![1, 2, 8]));
    }

    #[test]
    fn big_integer_72_bits() {
        // <<(2^72 - 1):72>> = nine 0xFF bytes.
        let big = (NumBigInt::from(1u8) << 72u32) - NumBigInt::from(1u8);
        let mut b = BinaryBuilder::new();
        b.push_integer(&Term::bigint_or_int(big), 72, BuildFlags::default())
            .unwrap();
        assert_eq!(b.finish().unwrap(), Term::binary(vec![0xFF; 9]));
    }
}
