//! Property tests for the binary-match bit-extraction math.
//!
//! These verify [`BinaryMatchContext::get_integer`] against an independent
//! reference computation across endianness, sign, and field sizes. The
//! reference is deliberately written differently from the implementation (it
//! reconstructs the value from the source bytes via direct shifts) so the two
//! cannot share a bug.

use std::sync::Arc;

use dreamvm_term::{BinaryMatchContext, FieldFlags, Term};
use num_bigint::BigInt;
use proptest::prelude::*;

/// Reference: read `num_bits` MSB-first big-endian as an unsigned u128.
/// Caller guarantees `num_bits <= 64` and the buffer is long enough.
fn ref_big_endian_unsigned(bytes: &[u8], start_bit: usize, num_bits: usize) -> u128 {
    let mut acc: u128 = 0;
    for i in 0..num_bits {
        let idx = start_bit + i;
        let bit = (bytes[idx / 8] >> (7 - (idx % 8))) & 1;
        acc = (acc << 1) | (bit as u128);
    }
    acc
}

fn ref_bigint_magnitude(bytes: &[u8], start_bit: usize, num_bits: usize, little: bool) -> BigInt {
    if little && num_bits >= 8 {
        let full_bytes = num_bits / 8;
        let rem_bits = num_bits % 8;
        let mut offset = start_bit;
        let mut magnitude = BigInt::from(0u8);
        for byte_index in 0..full_bytes {
            let mut byte = 0u8;
            for _ in 0..8 {
                byte = (byte << 1) | ((bytes[offset / 8] >> (7 - offset % 8)) & 1);
                offset += 1;
            }
            magnitude += BigInt::from(byte) << (8 * byte_index);
        }
        if rem_bits != 0 {
            let mut byte = 0u8;
            for _ in 0..rem_bits {
                byte = (byte << 1) | ((bytes[offset / 8] >> (7 - offset % 8)) & 1);
                offset += 1;
            }
            magnitude += BigInt::from(byte) << (8 * full_bytes);
        }
        magnitude
    } else {
        let mut magnitude = BigInt::from(0u8);
        for bit in start_bit..start_bit + num_bits {
            let value = (bytes[bit / 8] >> (7 - bit % 8)) & 1;
            magnitude = (magnitude << 1) | BigInt::from(value);
        }
        magnitude
    }
}

proptest! {
    /// Unsigned big-endian extraction matches the reference, for sizes that
    /// fit comfortably in i64 (so the result is always a small Int).
    #[test]
    fn unsigned_big_endian_matches_reference(
        bytes in proptest::collection::vec(any::<u8>(), 1..16),
        num_bits in 1usize..=56,
    ) {
        prop_assume!(bytes.len() * 8 >= num_bits);
        let mut ctx = BinaryMatchContext::from_bytes(Arc::from(bytes.clone()));
        let got = ctx.get_integer(num_bits, FieldFlags::default()).unwrap();
        let expected = ref_big_endian_unsigned(&bytes, 0, num_bits) as i64;
        prop_assert_eq!(got, Term::int(expected));
        // Position advanced by exactly num_bits.
        prop_assert_eq!(ctx.bit_pos(), num_bits);
    }

    /// Signed extraction equals the unsigned value minus 2^num_bits when the
    /// top bit is set, matching two's complement.
    #[test]
    fn signed_matches_twos_complement(
        bytes in proptest::collection::vec(any::<u8>(), 1..16),
        num_bits in 1usize..=56,
    ) {
        prop_assume!(bytes.len() * 8 >= num_bits);
        let mut ctx = BinaryMatchContext::from_bytes(Arc::from(bytes.clone()));
        let f = FieldFlags { signed: true, ..Default::default() };
        let got = ctx.get_integer(num_bits, f).unwrap();

        let magnitude = ref_big_endian_unsigned(&bytes, 0, num_bits) as i128;
        let top_set = (magnitude >> (num_bits - 1)) & 1 == 1;
        let expected = if top_set {
            magnitude - (1i128 << num_bits)
        } else {
            magnitude
        } as i64;
        prop_assert_eq!(got, Term::int(expected));
    }

    /// Little-endian, byte-multiple sizes equal the byte-reversed big-endian
    /// reading. (Independent reference: reverse the source byte order.)
    #[test]
    fn little_endian_byte_multiple_reverses_bytes(
        bytes in proptest::collection::vec(any::<u8>(), 1..8),
    ) {
        let num_bits = bytes.len() * 8;
        prop_assume!(num_bits <= 56);
        let mut ctx = BinaryMatchContext::from_bytes(Arc::from(bytes.clone()));
        let f = FieldFlags { little: true, ..Default::default() };
        let got = ctx.get_integer(num_bits, f).unwrap();

        // Reference: little-endian value = sum bytes[k] << (8*k).
        let mut expected: i64 = 0;
        for (k, b) in bytes.iter().enumerate() {
            expected |= (*b as i64) << (8 * k);
        }
        prop_assert_eq!(got, Term::int(expected));
    }

    /// Sequential extraction consumes exactly the right number of bits and
    /// leaves the rest available.
    #[test]
    fn sequential_extraction_tracks_position(
        bytes in proptest::collection::vec(any::<u8>(), 4..16),
        a_bits in 1usize..=16,
        b_bits in 1usize..=16,
    ) {
        prop_assume!(bytes.len() * 8 >= a_bits + b_bits);
        let mut ctx = BinaryMatchContext::from_bytes(Arc::from(bytes.clone()));
        let total = bytes.len() * 8;

        let _ = ctx.get_integer(a_bits, FieldFlags::default()).unwrap();
        prop_assert_eq!(ctx.bit_pos(), a_bits);
        let _ = ctx.get_integer(b_bits, FieldFlags::default()).unwrap();
        prop_assert_eq!(ctx.bit_pos(), a_bits + b_bits);
        prop_assert_eq!(ctx.bits_remaining(), total - a_bits - b_bits);
    }

    /// Asking for more bits than remain fails and does not advance.
    #[test]
    fn over_read_fails_without_advancing(
        bytes in proptest::collection::vec(any::<u8>(), 1..8),
    ) {
        let total = bytes.len() * 8;
        let mut ctx = BinaryMatchContext::from_bytes(Arc::from(bytes));
        let result = ctx.get_integer(total + 1, FieldFlags::default());
        prop_assert!(result.is_err());
        prop_assert_eq!(ctx.bit_pos(), 0);
    }

    /// Wide extraction matches an independent incremental reference across
    /// aligned and unaligned starts, partial bytes, signs, and byte order.
    #[test]
    fn wide_integer_extraction_matches_incremental_reference(
        bytes in proptest::collection::vec(any::<u8>(), 10..80),
        start_bit in 0usize..16,
        requested_bits in 65usize..=512,
        little in any::<bool>(),
        signed in any::<bool>(),
    ) {
        let available = bytes.len() * 8 - start_bit;
        prop_assume!(available >= 65);
        let num_bits = requested_bits.min(available);
        let flags = FieldFlags {
            little,
            signed,
            native: false,
        };
        let magnitude = ref_bigint_magnitude(&bytes, start_bit, num_bits, little);
        let top_set = ((&magnitude >> (num_bits - 1)) & BigInt::from(1u8))
            == BigInt::from(1u8);
        let expected = if signed && top_set {
            magnitude - (BigInt::from(1u8) << num_bits)
        } else {
            magnitude
        };

        let mut ctx = BinaryMatchContext::from_bytes(Arc::from(bytes));
        ctx.set_bit_pos(start_bit).unwrap();
        let got = ctx.get_integer(num_bits, flags).unwrap();
        prop_assert_eq!(got, Term::bigint_or_int(expected));
        prop_assert_eq!(ctx.bit_pos(), start_bit + num_bits);
    }
}
