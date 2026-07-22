//! ETF edge-case differential battery: high-yield divergence spots.
//!
//! Covers the cases the `term_to_binary_otp_golden` battery does not:
//!
//!  - Floats: negative zero, subnormals, inf/NaN rejection.
//!  - Integers: SMALL_BIG_EXT vs LARGE_BIG_EXT 255/256-byte boundary.
//!  - Strings: STRING_EXT/LIST_EXT boundary at 65535/65536 elements.
//!  - Bitstrings: <<0:1>> (1-bit), <<255:8>> (byte-aligned stays BINARY_EXT).
//!  - `binary_to_term` error shapes: empty, truncated, unknown tag.
//!  - Compressed round-trip: DREAM decodes COMPRESSED_EXT (zlib-framed) payloads.
//!
//! All golden byte vectors are captured from OTP 29.0.1 via
//! `mise exec erlang -- escript` against the `mise.toml`-pinned toolchain.
//! The probe commands are reproduced in comments next to each constant.
//!
//! OTP sources cited:
//!  - `erts/emulator/beam/external.c` `enc_term` / `dec_term`
//!  - `erts/emulator/beam/external.h` (tag constants)

use std::sync::Arc;

use dreamvm_etf::{EtfError, binary_to_term, term_to_binary};
use dreamvm_term::Term;
use num_bigint::BigInt as NumBigInt;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a DREAM atom term from a UTF-8 name.
fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

/// Assert `term_to_binary(term)` equals the OTP-29.0.1 golden bytes exactly.
fn assert_golden(term: &Term, expected: &[u8], label: &str) {
    let got = term_to_binary(term).expect("term_to_binary must succeed");
    assert_eq!(
        got, expected,
        "{label}: DREAM bytes diverge from OTP 29.0.1\n  got:      {got:?}\n  expected: {expected:?}"
    );
}

fn one_bit_prefixed(bytes: &[u8]) -> Arc<[u8]> {
    let mut packed = vec![0_u8; bytes.len() + 1];
    for (index, byte) in bytes.iter().copied().enumerate() {
        packed[index] |= byte >> 1;
        packed[index + 1] |= byte << 7;
    }
    packed.into()
}

// ---------------------------------------------------------------------------
// Floats: negative zero, subnormals, inf/NaN rejection.
//
// OTP external.c FLOAT_DEF under DFLAG_NEW_FLOATS (the modern default):
// emits NEW_FLOAT_EXT (tag 70) as the raw IEEE-754 64-bit big-endian word.
// EtfFloat::try_from(f64) rejects non-finite values at construction.
// ---------------------------------------------------------------------------

/// Negative zero round-trips and emits the correct IEEE-754 negative-zero
/// bit pattern.
///
/// OTP 29.0.1: `term_to_binary(-0.0)` -> `<<131,70,128,0,0,0,0,0,0,0>>`
/// IEEE-754: sign=1, exponent=0, mantissa=0 -> 0x8000_0000_0000_0000.
#[test]
fn float_negative_zero_byte_exact() {
    // OTP 29.0.1: term_to_binary(-0.0) = <<131,70,128,0,0,0,0,0,0,0>>
    let neg_zero = Term::float(-0.0_f64);
    assert_golden(&neg_zero, &[131, 70, 128, 0, 0, 0, 0, 0, 0, 0], "neg_zero");
}

/// Negative zero round-trips: DREAM encodes it and decodes back to -0.0.
///
/// OTP guarantees `binary_to_term(term_to_binary(-0.0)) =:= -0.0` (it
/// preserves the sign bit). DREAM must do the same.
#[test]
fn float_negative_zero_round_trip() {
    let neg_zero = Term::float(-0.0_f64);
    let bytes = term_to_binary(&neg_zero).unwrap();
    let back = binary_to_term(&bytes).unwrap();
    // Verify via the bit pattern: -0.0 and 0.0 compare equal as f64 via
    // `==`, so we check the IEEE-754 bit representation directly.
    match back.as_float() {
        Some(f) => {
            let bits = f.to_bits();
            assert_eq!(
                bits,
                (-0.0_f64).to_bits(),
                "neg-zero round-trip must preserve the negative-zero bit pattern (got 0x{bits:016x})"
            );
        }
        None => panic!("expected float, got {back:?}"),
    }
}

/// The smallest positive subnormal float encodes as NEW_FLOAT_EXT and
/// round-trips correctly.
///
/// OTP 29.0.1: `term_to_binary(5.0e-324)` -> `<<131,70,0,0,0,0,0,0,0,1>>`
/// IEEE-754: the smallest denormal has bit pattern 0x0000_0000_0000_0001.
#[test]
fn float_subnormal_byte_exact() {
    // 5.0e-324 is the smallest positive denormal (one ULP above zero).
    // OTP 29.0.1: term_to_binary(5.0e-324) = <<131,70,0,0,0,0,0,0,0,1>>
    let sub = Term::float(5.0e-324_f64);
    assert_golden(&sub, &[131, 70, 0, 0, 0, 0, 0, 0, 0, 1], "subnormal");
}

/// Infinity cannot be encoded: DREAM surfaces this as `UnsupportedTermShape`.
///
/// OTP: `term_to_binary(1/0)` raises `badarith` (the division fails before
/// `term_to_binary` is called). A non-finite float encoded directly raises
/// `badarg`. DREAM matches by refusing to encode non-finite values.
///
/// OTP source: `erts/emulator/beam/term_io.c` and `external.c` -- `EtfFloat`
/// enforces finiteness at construction (`try_from` returns an error for NaN
/// and infinity), so the encoder is never handed a non-finite value.
#[test]
fn float_infinity_encode_is_error() {
    let inf = Term::float(f64::INFINITY);
    let result = term_to_binary(&inf);
    assert!(
        matches!(result, Err(EtfError::UnsupportedTermShape { .. })),
        "inf must fail with UnsupportedTermShape, got: {result:?}"
    );
}

/// NaN cannot be encoded for the same reason.
#[test]
fn float_nan_encode_is_error() {
    let nan = Term::float(f64::NAN);
    let result = term_to_binary(&nan);
    assert!(
        matches!(result, Err(EtfError::UnsupportedTermShape { .. })),
        "NaN must fail with UnsupportedTermShape, got: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Integers: SMALL_BIG_EXT / LARGE_BIG_EXT boundary.
//
// OTP external.c `enc_big`: uses SMALL_BIG_EXT (tag 110) when the magnitude
// fits in at most 255 base-256 digits, else LARGE_BIG_EXT (tag 111).
// ---------------------------------------------------------------------------

/// A bignum requiring exactly 255 magnitude bytes still uses SMALL_BIG_EXT.
///
/// The boundary value is (2^(255*8)) - 1: all 255 bytes are 0xFF.
/// OTP 29.0.1: `term_to_binary((1 bsl (255*8)) - 1)` starts with
/// `<<131, 110, 255, 0, ...>>` (tag 110, n=255, sign=0, 255 * 0xFF bytes).
///
/// OTP source: `external.c` `enc_big` -- `if (n <= 255) *ep++ = SMALL_BIG_EXT`.
#[test]
fn bignum_small_big_ext_at_255_byte_boundary() {
    // (2^(255*8)) - 1 has exactly 255 little-endian base-256 digits, all 0xFF.
    let big255: NumBigInt = (NumBigInt::from(1u64) << (255 * 8)) - NumBigInt::from(1u64);
    let term = Term::bigint_or_int(big255);
    let bytes = term_to_binary(&term).unwrap();
    // tag=110 (SMALL_BIG_EXT), n=255, sign=0, then 255 * 0xFF bytes.
    // OTP 29.0.1: term_to_binary((1 bsl (255*8)) - 1) =
    //   <<131,110,255,0,255,...,255>> (3-byte header + 255 data bytes = 259 total)
    assert_eq!(bytes[0], 131, "version byte");
    assert_eq!(bytes[1], 110, "SMALL_BIG_EXT tag");
    assert_eq!(bytes[2], 255, "n=255 magnitude bytes");
    assert_eq!(bytes[3], 0, "positive sign");
    assert!(
        bytes[4..].iter().all(|&b| b == 255),
        "all magnitude bytes must be 0xFF"
    );
    assert_eq!(
        bytes.len(),
        259,
        "1(version)+1(tag)+1(n)+1(sign)+255(data) = 259"
    );
    // Round-trip
    let back = binary_to_term(&bytes).unwrap();
    assert_eq!(back, term, "SMALL_BIG_EXT round-trip at 255-byte boundary");
}

/// A bignum requiring exactly 256 magnitude bytes crosses to LARGE_BIG_EXT.
///
/// The boundary value is 2^(255*8): the leading bit pushes magnitude to 256
/// bytes (1 byte of 0x01 followed by 255 bytes of 0x00 in LE).
/// OTP 29.0.1: `term_to_binary(1 bsl (255*8))` starts with
/// `<<131, 111, 0,0,1,0, 0, ...>>` (tag 111, n=256 in 4-byte BE, sign=0).
///
/// OTP source: `external.c` `enc_big` -- `else *ep++ = LARGE_BIG_EXT`.
#[test]
fn bignum_large_big_ext_at_256_byte_boundary() {
    // 2^(255*8) has exactly 256 little-endian base-256 digits: [0]*255 + [1].
    let big256: NumBigInt = NumBigInt::from(1u64) << (255 * 8);
    let term = Term::bigint_or_int(big256);
    let bytes = term_to_binary(&term).unwrap();
    // OTP 29.0.1: term_to_binary(1 bsl (255*8)) =
    //   <<131,111, 0,0,1,0, 0, 0,...,0,1>>
    //   tag=111 (LARGE_BIG_EXT), n=256 (4-byte BE = 0x00000100), sign=0,
    //   then 256 magnitude bytes (255 zeros then 1).
    assert_eq!(bytes[0], 131, "version byte");
    assert_eq!(bytes[1], 111, "LARGE_BIG_EXT tag");
    let n = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
    assert_eq!(
        n, 256,
        "n must be 256 for LARGE_BIG_EXT at the 256-byte boundary"
    );
    assert_eq!(bytes[6], 0, "positive sign");
    // 255 zero bytes then one byte of value 1 (little-endian magnitude).
    assert!(
        bytes[7..7 + 255].iter().all(|&b| b == 0),
        "lower 255 magnitude bytes must be 0"
    );
    assert_eq!(bytes[7 + 255], 1, "top magnitude byte must be 1");
    assert_eq!(
        bytes.len(),
        263,
        "1(version)+1(tag)+4(n)+1(sign)+256(data) = 263, got: {len}",
        len = bytes.len()
    );
    // Round-trip
    let back = binary_to_term(&bytes).unwrap();
    assert_eq!(back, term, "LARGE_BIG_EXT round-trip at 256-byte boundary");
}

// ---------------------------------------------------------------------------
// Strings/lists: STRING_EXT vs LIST_EXT boundary.
//
// OTP external.c `enc_term` LIST_EXT / STRING_EXT arm: STRING_EXT (tag 107)
// is emitted for a proper list of byte-valued integers (0..=255) whose
// length fits in a u16 (at most 65535 elements). Anything longer or
// containing non-byte values uses LIST_EXT (tag 108).
// ---------------------------------------------------------------------------

/// A proper list of 65535 byte-valued integers uses STRING_EXT (tag 107).
///
/// OTP 29.0.1: `term_to_binary(lists:duplicate(65535, 1))` emits tag 107,
/// length <<255,255>>, then 65535 bytes of value 1.
/// OTP source: `external.c` enc_term STRING_EXT condition:
/// `if (is_byte_list && len <= 0xffff) -> STRING_EXT`.
#[test]
fn string_ext_at_65535_boundary() {
    // 65535 ones -- the maximum list length for STRING_EXT.
    let list = (0..65535_u32)
        .rev()
        .fold(Term::nil(), |acc, _| Term::cons(Term::from(1i64), acc));
    let bytes = term_to_binary(&list).unwrap();
    // STRING_EXT: tag 107, u16-BE length, then the bytes.
    // OTP 29.0.1: term_to_binary(lists:duplicate(65535, 1)) =
    //   <<131, 107, 255, 255, 1, 1, ...>> (65535 * 1's)
    assert_eq!(bytes[0], 131, "version byte");
    assert_eq!(bytes[1], 107, "STRING_EXT tag at length 65535");
    assert_eq!(bytes[2], 255, "length high byte = 255");
    assert_eq!(bytes[3], 255, "length low byte = 255");
    assert_eq!(bytes.len(), 4 + 65535, "header(4) + 65535 data bytes");
    // Round-trip
    let back = binary_to_term(&bytes).unwrap();
    assert_eq!(back, list, "STRING_EXT 65535-byte round-trip");
}

/// A proper list of 65536 byte-valued integers uses LIST_EXT (tag 108),
/// because 65536 does not fit in a u16.
///
/// OTP 29.0.1: `term_to_binary(lists:duplicate(65536, 1))` emits tag 108.
/// OTP source: same condition -- `len <= 0xffff` fails for 65536.
#[test]
fn list_ext_at_65536_boundary() {
    // 65536 ones -- one past STRING_EXT limit.
    let list = (0..65536_u32)
        .rev()
        .fold(Term::nil(), |acc, _| Term::cons(Term::from(1i64), acc));
    let bytes = term_to_binary(&list).unwrap();
    // LIST_EXT: tag 108, u32-BE element count, elements, then the NIL tail.
    // OTP 29.0.1: term_to_binary(lists:duplicate(65536, 1)) = <<131, 108, ...>>
    assert_eq!(bytes[0], 131, "version byte");
    assert_eq!(bytes[1], 108, "LIST_EXT tag at length 65536");
    let count = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
    assert_eq!(
        count, 65536,
        "LIST_EXT must carry the full 65536 element count"
    );
    // Round-trip
    let back = binary_to_term(&bytes).unwrap();
    assert_eq!(back, list, "LIST_EXT 65536-element round-trip");
}

// ---------------------------------------------------------------------------
// Bitstrings: <<0:1>>, <<255:8>>.
//
// OTP: a sub-byte bitstring uses BIT_BINARY_EXT (tag 77); a byte-aligned
// value uses BINARY_EXT (tag 109). The canonical-repr invariant in dreamvm-
// term keeps them separate.
// ---------------------------------------------------------------------------

/// <<0:1>> encodes as BIT_BINARY_EXT (tag 77), bytes=[0], bits_in_last_byte=1.
///
/// OTP 29.0.1: `term_to_binary(<<0:1>>)` -> `<<131,77,0,0,0,1,1,0>>`
/// (version 131, tag 77, len=1 u32, bits=1, data=0).
#[test]
fn bitstring_one_bit_byte_exact() {
    // <<0:1>>: 1 significant bit, value 0, stored MSB-first in byte 0x00.
    let data: Arc<[u8]> = Arc::from([0u8].as_slice());
    let bits = Term::bitstring(data, 0, 1);
    // OTP 29.0.1: term_to_binary(<<0:1>>) = <<131,77,0,0,0,1,1,0>>
    assert_golden(&bits, &[131, 77, 0, 0, 0, 1, 1, 0], "bitstring_0_1bit");
}

/// <<255:8>> == <<255>> is byte-aligned; it encodes as BINARY_EXT (tag 109),
/// not BIT_BINARY_EXT.
///
/// OTP 29.0.1: `term_to_binary(<<255>>)` -> `<<131,109,0,0,0,1,255>>`
/// (version 131, tag 109, len=1 u32, data=255).
#[test]
fn byte_aligned_8bit_is_binary_ext() {
    // <<255>> is a 1-byte binary; Term::binary promotes it to Repr::Binary.
    let b = Term::binary(vec![255u8]);
    // OTP 29.0.1: term_to_binary(<<255>>) = <<131,109,0,0,0,1,255>>
    assert_golden(&b, &[131, 109, 0, 0, 0, 1, 255], "binary_255");
}

#[test]
fn large_subbinary_encodes_only_its_value_window() {
    let parent = Term::binary((0..=255).collect());
    let subbinary = parent.binary_subrange(80, 100).expect("valid subrange");
    let owned = Term::binary((80..180).collect());

    assert_eq!(subbinary, owned);
    assert_eq!(subbinary.binary_referenced_byte_size(), Some(256));
    assert_eq!(
        term_to_binary(&subbinary).expect("subbinary encodes"),
        term_to_binary(&owned).expect("owned binary encodes")
    );
}

#[test]
fn unaligned_large_binary_encodes_only_its_canonical_value() {
    let value: Vec<u8> = (0..200).collect();
    let retained = Term::bitstring(one_bit_prefixed(&value), 1, 200 * 8);
    let owned = Term::binary(value);

    assert_eq!(retained, owned);
    assert_eq!(retained.binary_referenced_byte_size(), Some(201));
    assert_eq!(
        term_to_binary(&retained).expect("retained binary encodes"),
        term_to_binary(&owned).expect("owned binary encodes")
    );
}

// ---------------------------------------------------------------------------
// `binary_to_term` error shapes.
//
// OTP: all malformed inputs raise `badarg`. DREAM must map them to Err(_).
// ---------------------------------------------------------------------------

/// Empty byte slice -> error (no version byte).
///
/// OTP: `binary_to_term(<<>>)` raises `badarg`.
#[test]
fn b2t_empty_is_error() {
    assert!(
        binary_to_term(&[]).is_err(),
        "empty slice must be an error (OTP: badarg)"
    );
}

/// A truncated SMALL_INTEGER_EXT (version + tag, missing the data byte) ->
/// error.
///
/// OTP: `binary_to_term(<<131, 97>>)` raises `badarg` (truncated).
#[test]
fn b2t_truncated_small_integer_is_error() {
    assert!(
        binary_to_term(&[131, 97]).is_err(),
        "truncated SMALL_INTEGER_EXT must be an error (OTP: badarg)"
    );
}

/// An unknown tag byte after the version prefix -> error.
///
/// OTP: `binary_to_term(<<131, 255, 0, 0>>)` raises `badarg` (unknown tag 255).
#[test]
fn b2t_unknown_tag_is_error() {
    assert!(
        binary_to_term(&[131, 255, 0, 0]).is_err(),
        "unknown tag 255 must be an error (OTP: badarg)"
    );
}

/// Wrong version byte -> error.
///
/// OTP: `binary_to_term(<<130, 97, 1>>)` raises `badarg` (wrong version 130).
#[test]
fn b2t_wrong_version_byte_is_error() {
    assert!(
        binary_to_term(&[130, 97, 1]).is_err(),
        "wrong version byte 130 must be an error (OTP: badarg)"
    );
}

// ---------------------------------------------------------------------------
// Compressed round-trip: DREAM decodes COMPRESSED_EXT (tag 80) payloads.
//
// DREAM's `binary_to_term` inflates COMPRESSED_EXT (tag 80) payloads via
// erly-etf's decoder. We verify that a hand-built COMPRESSED_EXT payload
// (identical to what OTP would produce and accept) round-trips correctly.
//
// `term_to_binary` in this crate does not emit COMPRESSED_EXT -- that lives
// in the BIF tier (`dreamvm-bif-erlang`). We test the *decode* path here.
//
// OTP source: `external.c` `dec_term` COMPRESSED_EXT arm: inflates the
// zlib stream, then passes the uncompressed payload to the main decoder.
// ---------------------------------------------------------------------------

/// A COMPRESSED_EXT payload (zlib-deflated inner term) decodes correctly.
///
/// Manually wraps a DREAM-encoded inner term in COMPRESSED_EXT framing
/// (tag 80, u32-BE uncompressed size, zlib deflate stream) and verifies
/// that `binary_to_term` inflates it and decodes the inner term.
#[test]
fn b2t_compressed_ext_decodes() {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    let inner_term = Term::tuple(vec![atom("ok"), Term::from(42i64)]);
    // Encode the inner term without the leading 131 version byte.
    let inner_bytes = {
        let full = term_to_binary(&inner_term).unwrap();
        full[1..].to_vec()
    };
    let uncompressed_len = inner_bytes.len() as u32;

    // zlib-compress the inner payload.
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&inner_bytes).unwrap();
    let compressed = enc.finish().unwrap();

    // Build COMPRESSED_EXT: 131, tag=80, u32-BE uncompressed size, deflate.
    let mut payload = Vec::with_capacity(6 + compressed.len());
    payload.push(131u8);
    payload.push(80u8); // COMPRESSED_EXT tag
    payload.extend_from_slice(&uncompressed_len.to_be_bytes());
    payload.extend_from_slice(&compressed);

    // DREAM must decode this back to the original term.
    let decoded = binary_to_term(&payload).unwrap();
    assert_eq!(
        decoded, inner_term,
        "COMPRESSED_EXT must inflate and decode to the original term"
    );
}

/// A compressed map payload round-trips correctly.
#[test]
fn b2t_compressed_ext_map_round_trip() {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    let map_term = Term::map_from_pairs(vec![
        (atom("a"), Term::from(1i64)),
        (atom("b"), Term::from(2i64)),
    ]);
    let inner_bytes = {
        let full = term_to_binary(&map_term).unwrap();
        full[1..].to_vec()
    };
    let uncompressed_len = inner_bytes.len() as u32;

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&inner_bytes).unwrap();
    let compressed = enc.finish().unwrap();

    let mut payload = vec![131u8, 80u8];
    payload.extend_from_slice(&uncompressed_len.to_be_bytes());
    payload.extend_from_slice(&compressed);

    let decoded = binary_to_term(&payload).unwrap();
    assert_eq!(decoded, map_term, "compressed map must round-trip");
}

// ---------------------------------------------------------------------------
// Atom byte-length boundaries.
//
// SMALL_ATOM_UTF8_EXT (tag 119): UTF-8 byte length <= 255.
// ATOM_UTF8_EXT (tag 118): UTF-8 byte length > 255.
//
// OTP imposes a 255-byte limit on atom creation; `ATOM_UTF8_EXT` (tag 118)
// is theoretically reachable for atoms with multi-byte UTF-8 codepoints that
// together exceed 255 UTF-8 bytes. We test a 255-byte UTF-8 atom (maximum
// SMALL_ATOM_UTF8_EXT) and a 256-byte synthetic atom for the ATOM_UTF8_EXT
// path, since erly_symbols::Atom::from_utf8 is not limited by OTP's runtime
// restriction.
//
// OTP 29.0.1: `term_to_binary(list_to_atom(lists:duplicate(255, $x)))` ->
//   <<131, 119, 255, ...>> (SMALL_ATOM_UTF8_EXT, len=255, 255 'x' bytes).
// ---------------------------------------------------------------------------

/// A 255-byte atom name stays in SMALL_ATOM_UTF8_EXT (tag 119).
///
/// OTP 29.0.1: tag=119, 1-byte len=255, then 255 'x' bytes.
#[test]
fn atom_255_byte_utf8_is_small_atom_utf8_ext() {
    let name: String = "x".repeat(255);
    let a = atom(&name);
    let bytes = term_to_binary(&a).unwrap();
    // SMALL_ATOM_UTF8_EXT: tag=119, 1-byte length.
    // OTP 29.0.1: term_to_binary(list_to_atom(lists:duplicate(255, $x))) =
    //   <<131, 119, 255, 120,...,120>>
    assert_eq!(bytes[0], 131, "version byte");
    assert_eq!(bytes[1], 119, "SMALL_ATOM_UTF8_EXT tag");
    assert_eq!(bytes[2], 255, "len byte = 255");
    assert_eq!(bytes.len(), 3 + 255, "header(3) + 255 data bytes");
    // Round-trip
    let back = binary_to_term(&bytes).unwrap();
    assert_eq!(back, a, "255-byte atom round-trip");
}

/// A unicode atom whose UTF-8 byte length is 256 crosses to ATOM_UTF8_EXT
/// (tag 118), because the length does not fit in a single byte.
///
/// This exercises erly-etf's `write_atom_utf8`: `if (len <= 255)
/// SMALL_ATOM_UTF8_EXT; else ATOM_UTF8_EXT`.
///
/// Note: OTP limits atom creation to 255 bytes, so this scenario only arises
/// from `Atom::from_utf8` calls that bypass the OTP runtime limit (e.g. in
/// distribution message decoding or DREAM's internal tooling). We test the
/// encoder handles the tag selection correctly.
#[test]
fn atom_256_byte_utf8_is_atom_utf8_ext() {
    // 128 x U+0100 = 128 codepoints, each 2 UTF-8 bytes = 256 bytes total.
    let name: String = "\u{0100}".repeat(128);
    assert_eq!(name.len(), 256, "precondition: UTF-8 byte length is 256");
    let erl_atom = erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap();
    let a = Term::atom(erl_atom);
    let bytes = term_to_binary(&a).unwrap();
    // ATOM_UTF8_EXT: tag=118, 2-byte big-endian length=256.
    assert_eq!(bytes[1], 118, "ATOM_UTF8_EXT tag for 256-byte name");
    let len = u16::from_be_bytes([bytes[2], bytes[3]]);
    assert_eq!(len, 256, "2-byte length field must be 256");
    // Round-trip
    let back = binary_to_term(&bytes).unwrap();
    assert_eq!(back, a, "256-byte unicode atom round-trip");
}
