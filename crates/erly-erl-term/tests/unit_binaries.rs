//! Unit tests for binary segments: integer, string, /utf8, explicit-size.

use erly_erl_term::{ParseErrorKind, Term, parse_term};

#[test]
fn binary_empty() {
    assert_eq!(parse_term(b"<<>>."), Ok(Term::Binary(vec![])));
}

#[test]
fn binary_single_byte() {
    assert_eq!(parse_term(b"<<255>>."), Ok(Term::Binary(vec![255])));
}

#[test]
fn binary_multiple_bytes() {
    assert_eq!(parse_term(b"<<1,2,3>>."), Ok(Term::Binary(vec![1, 2, 3])));
}

#[test]
fn binary_string_form() {
    assert_eq!(
        parse_term(b"<<\"hello\">>."),
        Ok(Term::Binary(b"hello".to_vec()))
    );
}

#[test]
fn binary_string_utf8_specifier() {
    // <<"hello"/utf8>> -> same bytes as raw "hello" since it's all ASCII
    assert_eq!(
        parse_term(b"<<\"hello\"/utf8>>."),
        Ok(Term::Binary(b"hello".to_vec()))
    );
}

#[test]
fn binary_explicit_size_16bit() {
    // <<256:16>> -> 2 bytes: 0x01, 0x00
    assert_eq!(
        parse_term(b"<<256:16>>."),
        Ok(Term::Binary(vec![0x01, 0x00]))
    );
}

#[test]
fn binary_explicit_size_32bit() {
    // <<0x01020304:32>> -> 4 bytes
    assert_eq!(
        parse_term(b"<<16909060:32>>."),
        Ok(Term::Binary(vec![0x01, 0x02, 0x03, 0x04]))
    );
}

#[test]
fn binary_mixed_segments() {
    // <<"AB", 0>> -> [65, 66, 0]
    assert_eq!(
        parse_term(b"<<\"AB\", 0>>."),
        Ok(Term::Binary(vec![65, 66, 0]))
    );
}

#[test]
fn binary_byte_wraps_mod_256() {
    // <<256>> -> the value 256 mod 256 = 0
    assert_eq!(parse_term(b"<<256>>."), Ok(Term::Binary(vec![0])));
}

#[test]
fn binary_unsupported_float_spec_rejected() {
    // 1.0 is a float literal (not an integer), so the segment is unsupported.
    let err = parse_term(b"<<1.0/float>>.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Default-size typed segments (F-0006a)
// OTP default sizes: integer -> 8 bits, float -> 64 bits.
// ---------------------------------------------------------------------------

#[test]
fn binary_integer_no_size_slash_integer() {
    // <<1/integer>> -> same as <<1>> -> [1]
    assert_eq!(parse_term(b"<<1/integer>>."), Ok(Term::Binary(vec![1])));
}

#[test]
fn binary_integer_no_size_slash_big() {
    // <<255/big>> -> default 8-bit big-endian unsigned -> [255]
    assert_eq!(parse_term(b"<<255/big>>."), Ok(Term::Binary(vec![255])));
}

#[test]
fn binary_integer_no_size_slash_unsigned() {
    // <<42/unsigned>> -> [42]
    assert_eq!(parse_term(b"<<42/unsigned>>."), Ok(Term::Binary(vec![42])));
}

#[test]
fn binary_float_no_size_slash_float() {
    // <<0.0/float>> -> 8 bytes of IEEE 754 big-endian zero
    let result = parse_term(b"<<0.0/float>>.");
    // 0.0 as f64 bits = 0x0000000000000000
    assert!(
        result.is_err(),
        "0.0 is a float token, not integer -- should fail at segment parse"
    );
}

#[test]
fn binary_integer_slash_float_default_size() {
    // <<1/float>> -> 64-bit IEEE 754 big-endian representation of 1.0
    // 1.0_f64 bits = 0x3FF0000000000000
    let expected = 1.0_f64.to_bits().to_be_bytes().to_vec();
    assert_eq!(
        parse_term(b"<<1/float>>."),
        Ok(Term::Binary(expected)),
        "<<1/float>> should use the default 64-bit float size"
    );
}

#[test]
fn binary_integer_with_explicit_size_and_type_specifier() {
    // <<255:8/big>> -> [255] (explicit size + type specifier, already supported)
    assert_eq!(parse_term(b"<<255:8/big>>."), Ok(Term::Binary(vec![255])));
}

#[test]
fn binary_negative_integer_segment() {
    // <<-1>> -> OTP wraps: (-1 % 256 + 256) % 256 = 255
    assert_eq!(parse_term(b"<<-1>>."), Ok(Term::Binary(vec![255])));
}

#[test]
fn binary_non_byte_aligned_rejected() {
    // <<1:7>> is a bit binary, not byte-aligned -- rejected at v0.1
    let err = parse_term(b"<<1:7>>.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment, got {err:?}"
    );
}

#[test]
fn unterminated_binary() {
    let err = parse_term(b"<<1,2,3.").unwrap_err();
    assert!(
        matches!(
            err.kind,
            ParseErrorKind::UnterminatedBinary
                | ParseErrorKind::UnexpectedToken { .. }
                | ParseErrorKind::BadBinarySegment { .. }
        ),
        "expected binary error, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// F-0002: /binary, /bits, /bitstring on an integer is a badarg in OTP
// OTP eval_bits.erl:169-175: bit_size(Val) raises badarg for integer Val.
// ---------------------------------------------------------------------------

#[test]
fn binary_integer_slash_binary_rejected() {
    // <<1/binary>> -- OTP raises badarg; we must surface a typed error.
    let err = parse_term(b"<<1/binary>>.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment for <<1/binary>>, got {err:?}"
    );
}

#[test]
fn binary_integer_slash_bits_rejected() {
    let err = parse_term(b"<<1/bits>>.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment for <<1/bits>>, got {err:?}"
    );
}

#[test]
fn binary_integer_slash_bitstring_rejected() {
    let err = parse_term(b"<<1/bitstring>>.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment for <<1/bitstring>>, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// F-0003: <<V:N/float>> -- integer value with explicit size and /float type
// OTP erl_bits.erl:155-156, eval_bits.erl:167-168.
// ---------------------------------------------------------------------------

#[test]
fn binary_integer_explicit_32_float() {
    // <<1:32/float>> -> 4 bytes, 32-bit big-endian IEEE 754 float for 1.0
    let expected = (1.0_f32).to_bits().to_be_bytes().to_vec();
    assert_eq!(
        parse_term(b"<<1:32/float>>."),
        Ok(Term::Binary(expected)),
        "<<1:32/float>> should produce 4 bytes of 32-bit IEEE 754 float"
    );
}

#[test]
fn binary_integer_explicit_64_float() {
    // <<1:64/float>> -> 8 bytes, 64-bit big-endian IEEE 754 float for 1.0
    let expected = (1.0_f64).to_bits().to_be_bytes().to_vec();
    assert_eq!(
        parse_term(b"<<1:64/float>>."),
        Ok(Term::Binary(expected)),
        "<<1:64/float>> should produce 8 bytes of 64-bit IEEE 754 float"
    );
}

#[test]
fn binary_integer_explicit_64_float_zero() {
    // <<0:64/float>> -> 8 zero bytes
    let expected = vec![0u8; 8];
    assert_eq!(
        parse_term(b"<<0:64/float>>."),
        Ok(Term::Binary(expected)),
        "<<0:64/float>> should produce 8 zero bytes"
    );
}

#[test]
fn binary_float_explicit_bad_size_rejected() {
    // <<1:24/float>> -- 24 bits is not a valid IEEE 754 width.
    let err = parse_term(b"<<1:24/float>>.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment for <<1:24/float>>, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// F-0004: /utf8 segment -- value must be in 0..=0x10FFFF before u32 cast
// OTP erts/emulator/beam/erl_bits.c::erts_bs_put_utf8 raises badarg for
// out-of-range values.  `value as u32` would silently truncate 2^32 -> 0.
// ---------------------------------------------------------------------------

#[test]
fn binary_utf8_2pow32_rejected() {
    // <<4294967296/utf8>> -- 2^32 is out of Unicode range; must be an error,
    // not <<0>> (which `value as u32` truncation would produce).
    let err = parse_term(b"<<4294967296/utf8>>.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment for <<4294967296/utf8>>, got {err:?}"
    );
}

#[test]
fn binary_utf8_negative_one_rejected() {
    // <<-1/utf8>> -- negative values are not valid Unicode codepoints.
    let err = parse_term(b"<<-1/utf8>>.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment for <<-1/utf8>>, got {err:?}"
    );
}
