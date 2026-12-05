//! Unit tests for binary segments: integer, string, /utf8, explicit-size.

use erly_etf::consult::{ParseErrorKind, Term, parse_term, print_term};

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
    // <<"hello"/utf8>> -> same bytes as raw "hello" since it's all ASCII.
    // Non-ASCII content is where /utf8 differs from the default string
    // segment (one 8-bit field per character): U+00E9 must encode as its
    // two UTF-8 bytes, not as the truncated single byte 233.
    assert_eq!(
        parse_term(b"<<\"hello\"/utf8>>."),
        Ok(Term::Binary(b"hello".to_vec()))
    );
    assert_eq!(
        parse_term("<<\"\u{00e9}\"/utf8>>.".as_bytes()),
        Ok(Term::Binary(vec![0xc3, 0xa9])),
        "/utf8 must emit U+00E9 as its two UTF-8 bytes"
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

// ---------------------------------------------------------------------------
// Default-size typed segments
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
    assert_eq!(parse_term(b"<<0.0/float>>."), Ok(Term::Binary(vec![0; 8])));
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
fn segment_conversion_errors_on_fused_negatives_report_at_the_digits() {
    // Inside `<<...>>` the digits of a fused negative literal start one
    // column later; OTP blames them, not the `-` (`erl_scan:string("<<-2#2>>",
    // {1,1})` answers `{illegal,integer}` at `{1,4}` and `"<<-1.0e999>>"`
    // `{illegal,float}` at the same position on OTP 29.1.2).
    let err = parse_term(b"<<-2#2>>.").unwrap_err();
    assert_eq!((err.line, err.col), (1, 4), "got {err:?}");
    let err = parse_term(b"<<-1.0e999>>.").unwrap_err();
    assert_eq!((err.line, err.col), (1, 4), "got {err:?}");
}

#[test]
fn binary_non_byte_aligned_produces_bitbinary() {
    // <<1:7>> is a 7-bit bitstring: value 1 packed MSB-first into the top of
    // a byte -> 0b0000001 in bits 6..0 -> 0b00000010 = 0x02, with 7 bits
    // significant. erly_etf::BitBinary already models this shape.
    let term = parse_term(b"<<1:7>>.").unwrap();
    match &term {
        Term::BitBinary(bb) => {
            assert_eq!(bb.bytes(), &[0x02]);
            assert_eq!(bb.bits_in_last_byte(), 7);
        }
        other => panic!("expected BitBinary, got {other:?}"),
    }
}

#[test]
fn unterminated_binary() {
    // End of input inside an open `<<...>>` reports `UnterminatedBinary`
    // at the opener's position. This is the exact-variant pin for the
    // `ParseErrorKind::UnterminatedBinary` diagnostic; the stray
    // term-terminator shape is pinned as `BadBinarySegment` in
    // `consult_unit_errors.rs`.
    let err = parse_term(b"<<1,2,3").unwrap_err();
    assert_eq!(err.kind, ParseErrorKind::UnterminatedBinary, "got {err:?}");
    assert_eq!((err.line, err.col), (1, 1), "got {err:?}");
}

// ---------------------------------------------------------------------------
// /binary, /bits, /bitstring on an integer is a badarg in OTP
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
// <<V:N/float>> -- integer value with explicit size and /float type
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
// <<V:16/float>> -- IEEE 754 half-precision (binary16).
// OTP rounds the double directly to binary16 (`FP16_FROM_FP64` in
// erts/emulator/beam/erl_bits.c), NOT a numeric truncation of the value.
// These tests use integer values (coerced to float); fractional values that
// would round differently through `f32` are in
// `half_floats_round_the_double_once`. The expected byte pairs below are
// the committed oracle rows `binary: 16-bit half-precision float ...` in
// tests/fixtures/erl_term_oracle.toml, captured from the pinned OTP:
//   <<V:16/float>> = <<A,B>>  for V in {1, -2, 65504, 0, 100000}.
// ---------------------------------------------------------------------------

#[test]
fn binary_float_16_one() {
    // <<1:16/float>> -> integer 1 coerced to float, half-precision 1.0 = 0x3C00.
    // A byte truncation would emit [0x00, 0x01] instead of the IEEE binary16
    // 1.0 = 0x3C00.
    assert_eq!(
        parse_term(b"<<1:16/float>>."),
        Ok(Term::Binary(vec![0x3C, 0x00])),
        "<<1:16/float>> must coerce int 1 to binary16 1.0, not emit 0x0001"
    );
}

#[test]
fn binary_float_16_negative_two() {
    // <<-2:16/float>> -> half-precision -2.0 = 0xC000 big-endian (sign bit set).
    assert_eq!(
        parse_term(b"<<-2:16/float>>."),
        Ok(Term::Binary(vec![0xC0, 0x00])),
        "<<-2:16/float>> must be IEEE binary16 -2.0 (sign bit set)"
    );
}

#[test]
fn binary_float_16_max_half() {
    // <<65504:16/float>> -> largest finite half = 0x7BFF big-endian.
    assert_eq!(
        parse_term(b"<<65504:16/float>>."),
        Ok(Term::Binary(vec![0x7B, 0xFF])),
        "<<65504:16/float>> must be the max finite binary16 value"
    );
}

#[test]
fn binary_float_16_zero() {
    // <<0:16/float>> -> +0.0 = 0x0000 big-endian.
    assert_eq!(
        parse_term(b"<<0:16/float>>."),
        Ok(Term::Binary(vec![0x00, 0x00])),
        "<<0:16/float>> must be binary16 +0.0"
    );
}

#[test]
fn binary_float_16_overflow_to_infinity() {
    // <<100000:16/float>> -> 1e5 exceeds the half-precision range and OTP
    // overflows to +infinity = 0x7C00 big-endian.
    assert_eq!(
        parse_term(b"<<100000:16/float>>."),
        Ok(Term::Binary(vec![0x7C, 0x00])),
        "<<100000:16/float>> must overflow to binary16 +infinity"
    );
}

#[test]
fn binary_float_16_little_endian() {
    // <<1:16/float-little>> -> 0x3C00 byte-reversed = [0x00, 0x3C].
    assert_eq!(
        parse_term(b"<<1:16/float-little>>."),
        Ok(Term::Binary(vec![0x00, 0x3C])),
        "<<1:16/float-little>> must byte-reverse the big-endian binary16"
    );
}

// ---------------------------------------------------------------------------
// /utf8 segment: value must be in 0..=0x10FFFF before u32 cast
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

// ---------------------------------------------------------------------------
// utf16 / utf32, signed, little / native, and sub-byte segments.
//
// Construction semantics mirror OTP's eval_bits:expr_grp/3 (the evaluator
// erl_parse:parse_term/1 runs over a `<<...>>` literal). Expected bytes are
// hand-computed from the Erlang binary-syntax rules.
// ---------------------------------------------------------------------------

fn bits(term: &Term) -> (&[u8], u8) {
    match term {
        Term::BitBinary(bb) => (bb.bytes(), bb.bits_in_last_byte()),
        other => panic!("expected BitBinary, got {other:?}"),
    }
}

#[test]
fn binary_explicit_size_16bit_big_and_little() {
    // 300 = 0x012C. Big-endian: [0x01, 0x2C]. Little-endian: byte-reversed.
    assert_eq!(
        parse_term(b"<<300:16>>."),
        Ok(Term::Binary(vec![0x01, 0x2C]))
    );
    assert_eq!(
        parse_term(b"<<300:16/little>>."),
        Ok(Term::Binary(vec![0x2C, 0x01]))
    );
    assert_eq!(
        parse_term(b"<<300:16/big>>."),
        Ok(Term::Binary(vec![0x01, 0x2C]))
    );
}

#[test]
fn binary_signed_negative_segment() {
    // -1 in 8 bits is 0xFF (two's complement); `signed` is accepted and does
    // not change the constructed bytes vs the default unsigned emission.
    assert_eq!(
        parse_term(b"<<-1:8/signed>>."),
        Ok(Term::Binary(vec![0xFF]))
    );
    assert_eq!(parse_term(b"<<-1:8>>."), Ok(Term::Binary(vec![0xFF])));
    // -2 = 0xFFFE big-endian, byte-reversed for little.
    assert_eq!(
        parse_term(b"<<-2:16/big-signed>>."),
        Ok(Term::Binary(vec![0xFF, 0xFE]))
    );
    assert_eq!(
        parse_term(b"<<-2:16/little-signed>>."),
        Ok(Term::Binary(vec![0xFE, 0xFF]))
    );
}

#[test]
fn binary_native_endianness_resolves_to_host() {
    // `native` resolves to the host byte order. The build targets are
    // little-endian, so <<300:16/native>> == <<300:16/little>>.
    let native = parse_term(b"<<300:16/native>>.").unwrap();
    if cfg!(target_endian = "little") {
        assert_eq!(native, Term::Binary(vec![0x2C, 0x01]));
    } else {
        assert_eq!(native, Term::Binary(vec![0x01, 0x2C]));
    }
}

#[test]
fn binary_utf16_char_literal() {
    // <<$A/utf16>> -> codepoint 65 as big-endian UTF-16 -> [0x00, 0x41].
    assert_eq!(
        parse_term(b"<<$A/utf16>>."),
        Ok(Term::Binary(vec![0x00, 0x41]))
    );
    assert_eq!(
        parse_term(b"<<$A/utf16-little>>."),
        Ok(Term::Binary(vec![0x41, 0x00]))
    );
}

#[test]
fn binary_utf16_surrogate_pair() {
    // U+1F600 encodes as the UTF-16 surrogate pair D83D DE00 (big-endian).
    assert_eq!(
        parse_term(b"<<128512/utf16>>."),
        Ok(Term::Binary(vec![0xD8, 0x3D, 0xDE, 0x00]))
    );
}

#[test]
fn binary_utf32_char_literal() {
    // <<$A/utf32>> -> codepoint 65 as big-endian UTF-32 -> [0,0,0,65].
    assert_eq!(
        parse_term(b"<<$A/utf32>>."),
        Ok(Term::Binary(vec![0x00, 0x00, 0x00, 0x41]))
    );
    assert_eq!(
        parse_term(b"<<$A/utf32-little>>."),
        Ok(Term::Binary(vec![0x41, 0x00, 0x00, 0x00]))
    );
}

#[test]
fn binary_string_utf16() {
    // <<"AB"/utf16>> -> [0x00,0x41, 0x00,0x42].
    assert_eq!(
        parse_term(b"<<\"AB\"/utf16>>."),
        Ok(Term::Binary(vec![0x00, 0x41, 0x00, 0x42]))
    );
}

#[test]
fn binary_sub_byte_produces_bitbinary() {
    // <<5:3>> -> value 5 = 0b101 packed MSB-first into the top of a byte ->
    // 0b10100000 = 0xA0, 3 significant bits.
    let t = parse_term(b"<<5:3>>.").unwrap();
    assert_eq!(bits(&t), (&[0xA0u8][..], 3));
}

#[test]
fn binary_single_bit_segments() {
    // <<1:1, 0:1, 1:1>> -> bits 1,0,1 -> 0b10100000 = 0xA0, 3 bits.
    let t = parse_term(b"<<1:1,0:1,1:1>>.").unwrap();
    assert_eq!(bits(&t), (&[0xA0u8][..], 3));
}

#[test]
fn binary_sub_byte_multibyte() {
    // <<300:12>> -> 12-bit big-endian: 0x12C -> 0001 0010 1100 packed
    // MSB-first -> [0x12, 0xC0] with 4 significant bits in the last byte.
    let t = parse_term(b"<<300:12>>.").unwrap();
    assert_eq!(bits(&t), (&[0x12u8, 0xC0][..], 4));
}

#[test]
fn binary_mixed_full_and_partial_bytes() {
    // <<1, 2, 5:3>> -> two full bytes then a 3-bit partial byte.
    let t = parse_term(b"<<1,2,5:3>>.").unwrap();
    assert_eq!(bits(&t), (&[0x01u8, 0x02, 0xA0][..], 3));
}

#[test]
fn binary_whole_bytes_after_a_partial_byte() {
    // The reverse of binary_mixed_full_and_partial_bytes: a 3-bit segment
    // first, so every following whole byte straddles a byte boundary.
    // Bits: 101 | 00000001 | 00000010 -> 10100000 00100000 010 ->
    // [0xA0, 0x20, 0x40] with 3 significant bits in the last byte.
    let t = parse_term(b"<<5:3,1,2>>.").unwrap();
    assert_eq!(bits(&t), (&[0xA0u8, 0x20, 0x40][..], 3));
}

#[test]
fn binary_string_after_a_partial_byte() {
    // Same straddling path reached through a string segment rather than
    // integer segments. Bits: 1 | 'a' (0x61) | 'b' (0x62) ->
    // 1 01100001 01100010 -> 10110000 10110001 0 -> [0xB0, 0xB1, 0x00]
    // with 1 significant bit in the last byte.
    let t = parse_term(br#"<<1:1,"ab">>."#).unwrap();
    assert_eq!(bits(&t), (&[0xB0u8, 0xB1, 0x00][..], 1));
}

#[test]
fn binary_unit_multiplies_size() {
    // <<300:8/unit:2>> -> effective 8*2 = 16 bits -> [0x01, 0x2C].
    assert_eq!(
        parse_term(b"<<300:8/unit:2>>."),
        Ok(Term::Binary(vec![0x01, 0x2C]))
    );
    // <<1:2/unit:8>> -> effective 16 bits -> [0x00, 0x01].
    assert_eq!(
        parse_term(b"<<1:2/unit:8>>."),
        Ok(Term::Binary(vec![0x00, 0x01]))
    );
}

#[test]
fn binary_float_little_endian() {
    // <<1:32/float-little>> -> 32-bit IEEE 754 for 1.0, byte-reversed.
    let mut be = (1.0_f32).to_bits().to_be_bytes().to_vec();
    be.reverse();
    assert_eq!(parse_term(b"<<1:32/float-little>>."), Ok(Term::Binary(be)));
}

// ---- Round-trip: parse -> print -> parse produces the same term. ----

#[test]
fn binary_bitbinary_round_trips() {
    for src in [
        b"<<5:3>>.".as_slice(),
        b"<<1:1,0:1,1:1>>.".as_slice(),
        b"<<300:12>>.".as_slice(),
        b"<<1,2,5:3>>.".as_slice(),
        b"<<1:7>>.".as_slice(),
    ] {
        let term = parse_term(src).unwrap();
        let printed = print_term(&term);
        let reparsed = parse_term(format!("{printed}.").as_bytes()).unwrap();
        assert_eq!(reparsed, term, "round-trip failed for {printed}");
    }
}

// ---- Rejections: shapes OTP does not accept. ----

#[test]
fn binary_utf_with_size_rejected() {
    // utf types accept no size (OTP erl_bits.erl check_size_unit).
    let err = parse_term(b"<<65:8/utf8>>.").unwrap_err();
    assert!(matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }));
}

#[test]
fn binary_integer_unit_without_size_rejected() {
    // A unit with no explicit size is a check_unit error for integer segments.
    let err = parse_term(b"<<1/integer-unit:2>>.").unwrap_err();
    assert!(matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }));
}

#[test]
fn binary_conflicting_specifiers_rejected() {
    for src in [
        b"<<1:16/big-little>>.".as_slice(),
        b"<<1:8/signed-unsigned>>.".as_slice(),
        b"<<1:8/integer-float>>.".as_slice(),
    ] {
        let err = parse_term(src).unwrap_err();
        assert!(
            matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
            "expected BadBinarySegment for {}",
            String::from_utf8_lossy(src)
        );
    }
}

#[test]
fn binary_segment_bit_size_is_capped() {
    // `<<1:99999999999999999>>.` is twenty-three bytes of source that used
    // to reach `emit_int_bits` and abort the process on the allocation:
    // `Size * Unit` was only checked for arithmetic overflow, never for
    // magnitude. The source names the output size, so without a bound the
    // amplification is unlimited.
    let err = parse_term(b"<<1:99999999999999999>>.").unwrap_err();
    assert_eq!(
        err.kind,
        ParseErrorKind::BinarySegmentTooLarge {
            bits: 99_999_999_999_999_999,
            limit: 1 << 20,
        }
    );

    // The same for a size that stays small but multiplies past the cap
    // through `unit:`, and for the float path, which resolves its effective
    // size the same way.
    let err = parse_term(b"<<1:1000000/unit:8>>.").unwrap_err();
    assert_eq!(
        err.kind,
        ParseErrorKind::BinarySegmentTooLarge {
            bits: 8_000_000,
            limit: 1 << 20,
        }
    );
    let err = parse_term(b"<<1:100000000/float>>.").unwrap_err();
    assert!(matches!(
        err.kind,
        ParseErrorKind::BinarySegmentTooLarge { .. }
    ));
}

#[test]
fn a_size_times_unit_product_past_usize_reports_the_same_cap_error() {
    // `Size * Unit` beyond `usize` used to fail the `checked_mul` and surface
    // as the vaguer `BadBinarySegment`, so the *largest* requests were the
    // ones a caller matching `BinarySegmentTooLarge` missed. The product is
    // taken in `u128` now, and the reported figure is what the source asked
    // for rather than a saturated stand-in. The declared size here is
    // `usize::MAX` itself; it is the size-times-unit product that exceeds
    // `usize`.
    let source = format!("<<1:{}/unit:256>>.", usize::MAX);
    let err = parse_term(source.as_bytes()).unwrap_err();
    assert_eq!(
        err.kind,
        ParseErrorKind::BinarySegmentTooLarge {
            bits: usize::MAX as u128 * 256,
            limit: 1 << 20,
        }
    );
}

#[test]
fn binary_segment_at_the_cap_is_accepted() {
    // The cap admits exactly one megabit -- 128 KiB of output -- and the
    // next bit is rejected. Both sides are exercised so a future change to
    // the constant cannot silently move only one of them.
    let at_cap = parse_term(format!("<<1:{}>>.", 1u32 << 20).as_bytes()).expect("cap accepted");
    assert!(matches!(at_cap, Term::Binary(ref b) if b.len() == 128 * 1024));

    let err = parse_term(format!("<<1:{}>>.", (1u32 << 20) + 1).as_bytes()).unwrap_err();
    assert_eq!(
        err.kind,
        ParseErrorKind::BinarySegmentTooLarge {
            bits: (1 << 20) + 1,
            limit: 1 << 20,
        }
    );
}

#[test]
fn binary_float_literals_use_the_requested_size_and_endianness() {
    assert_eq!(
        parse_term(b"<<1.5/float,-2.5:32/float-little,-0.0:16/float>>."),
        Ok(Term::Binary(vec![
            0x3f, 0xf8, 0, 0, 0, 0, 0, 0, 0, 0, 0x20, 0xc0, 0x80, 0,
        ]))
    );
    assert_eq!(
        parse_term(b"<<+ 1.5:16/float,- 3.0:16/float>>."),
        Ok(Term::Binary(vec![0x3e, 0, 0xc2, 0]))
    );
    for source in [
        b"<<1.5>>.".as_slice(),
        b"<<1.5/utf8>>.",
        b"<<1.5:24/float>>.",
    ] {
        assert!(matches!(
            parse_term(source).unwrap_err().kind,
            ParseErrorKind::BadBinarySegment { .. }
        ));
    }
}

// ---------------------------------------------------------------------------
// Segment normalization: each expected value below is what `file:consult/1`
// returned on the pinned OTP 29.1.2 for the same source text.
// ---------------------------------------------------------------------------

fn bitstring(bytes: &[u8], bits_in_last_byte: u8) -> Term {
    Term::BitBinary(erly_etf::BitBinary::new(bytes.to_vec(), bits_in_last_byte).unwrap())
}

fn assert_consults(cases: &[(&str, Term)]) {
    for (source, expected) in cases {
        assert_eq!(
            parse_term(source.as_bytes()).as_ref(),
            Ok(expected),
            "{source}"
        );
    }
}

fn assert_refuses(sources: &[&str]) {
    for source in sources {
        let err = parse_term(source.as_bytes()).unwrap_err();
        assert!(
            matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
            "{source}: {err:?}"
        );
    }
}

#[test]
fn an_integer_wider_than_i128_keeps_the_low_bits_of_its_field() {
    let mut wide = vec![1];
    wide.extend([0; 15]);
    wide.push(1);
    assert_consults(&[
        (
            "<<340282366920938463463374607431768211457:8>>.",
            Term::Binary(vec![1]),
        ),
        (
            "<<-340282366920938463463374607431768211457:8>>.",
            Term::Binary(vec![255]),
        ),
        (
            "<<340282366920938463463374607431768211457:136>>.",
            Term::Binary(wide),
        ),
    ]);
    // A utf field cannot take a value that wide.
    assert_refuses(&["<<340282366920938463463374607431768211457/utf8>>."]);
}

/// `2^128 + 2^75 + 1`, `2^128 + 2^75`, and `2^128 + 3 * 2^75`: just above, at,
/// and at the next tie between the doubles around `2^128`.
const ABOVE_TIE: &str = "340282366920938501242306470388929921025";
const AT_TIE_TO_EVEN_BELOW: &str = "340282366920938501242306470388929921024";
const AT_TIE_TO_EVEN_ABOVE: &str = "340282366920938576800170196303253340160";
/// `2^1024 - 2^970`, the tie between `f64::MAX` and infinity, and one below.
const ROUNDS_TO_INFINITY: &str = "179769313486231580793728971405303415079934132710037826936173778980444968292764750946649017977587207096330286416692887910946555547851940402630657488671505820681908902000708383676273854845817711531764475730270069855571366959622842914819860834936475292719074168444365510704342711559699508093042880177904174497792";
const ROUNDS_TO_MAX: &str = "179769313486231580793728971405303415079934132710037826936173778980444968292764750946649017977587207096330286416692887910946555547851940402630657488671505820681908902000708383676273854845817711531764475730270069855571366959622842914819860834936475292719074168444365510704342711559699508093042880177904174497791";

#[test]
fn a_standalone_sign_applies_to_the_number_after_it() {
    assert_consults(&[
        (
            "<<+340282366920938463463374607431768211457:8>>.",
            Term::Binary(vec![1]),
        ),
        (
            "<<- 340282366920938463463374607431768211457:8>>.",
            Term::Binary(vec![255]),
        ),
        ("<<+5>>.", Term::Binary(vec![5])),
        ("<<- 5>>.", Term::Binary(vec![251])),
        ("<<+16#FF>>.", Term::Binary(vec![255])),
        ("<<-$a>>.", Term::Binary(vec![159])),
        ("<<- $a>>.", Term::Binary(vec![159])),
        ("<<+$a/utf8>>.", Term::Binary(b"a".to_vec())),
        (
            "<<- 1.5/float>>.",
            Term::Binary(vec![191, 248, 0, 0, 0, 0, 0, 0]),
        ),
    ]);
    assert_refuses(&["<<+ -5>>.", "<<- -5>>.", "<<+\"a\">>."]);
}

#[test]
fn a_wide_integer_in_a_float_field_rounds_to_the_nearest_double() {
    let float = |value: &str, size: &str| format!("<<{value}{size}/float>>.");
    let cases = [
        (
            float("340282366920938463463374607431768211457", ""),
            Term::Binary(vec![71, 240, 0, 0, 0, 0, 0, 0]),
        ),
        (
            float("-340282366920938463463374607431768211457", ""),
            Term::Binary(vec![199, 240, 0, 0, 0, 0, 0, 0]),
        ),
        (
            float("340282366920938463463374607431768211457", ":32"),
            Term::Binary(vec![127, 128, 0, 0]),
        ),
        (
            float("340282366920938463463374607431768211457", ":16"),
            Term::Binary(vec![124, 0]),
        ),
        (
            float(ABOVE_TIE, ""),
            Term::Binary(vec![71, 240, 0, 0, 0, 0, 0, 1]),
        ),
        (
            float(AT_TIE_TO_EVEN_BELOW, ""),
            Term::Binary(vec![71, 240, 0, 0, 0, 0, 0, 0]),
        ),
        (
            float(AT_TIE_TO_EVEN_ABOVE, ""),
            Term::Binary(vec![71, 240, 0, 0, 0, 0, 0, 2]),
        ),
        (
            float(ROUNDS_TO_MAX, ""),
            Term::Binary(vec![127, 239, 255, 255, 255, 255, 255, 255]),
        ),
    ];
    for (source, expected) in &cases {
        assert_eq!(
            parse_term(source.as_bytes()).as_ref(),
            Ok(expected),
            "{source}"
        );
    }
    assert_refuses(&[&float(ROUNDS_TO_INFINITY, "")]);
}

#[test]
fn a_nested_binary_is_a_bitstring_segment_value() {
    assert_consults(&[
        ("<<<<1,2>>/binary>>.", Term::Binary(vec![1, 2])),
        ("<<<<1:3>>/bits>>.", bitstring(&[0b0010_0000], 3)),
        ("<<<<1:3>>/bits-binary>>.", bitstring(&[0b0010_0000], 3)),
        ("<<<<1,2>>:1/binary>>.", Term::Binary(vec![1])),
        ("<<<<1,2>>:16/bits>>.", Term::Binary(vec![1, 2])),
        ("<<<<1>>/bytes-unit:8>>.", Term::Binary(vec![1])),
        ("<<<<1,2>>:2/binary-unit:4>>.", Term::Binary(vec![1])),
        ("<<<<1:4>>/binary-unit:4>>.", bitstring(&[0b0001_0000], 4)),
        ("<<<<1,2,3>>:3/binary-unit:3>>.", bitstring(&[1, 0], 1)),
        (
            "<<<<\"ab\">>/binary,<<1:1>>/bits>>.",
            bitstring(&[97, 98, 0b1000_0000], 1),
        ),
        ("<<<<1,2>>/binary, 3>>.", Term::Binary(vec![1, 2, 3])),
        ("<<0, <<>>/binary, 1>>.", Term::Binary(vec![0, 1])),
        ("<<<<<<1>>/binary>>/binary>>.", Term::Binary(vec![1])),
        ("<<<<7>>:all/binary>>.", Term::Binary(vec![7])),
        ("<<<<7>>:(all)/binary>>.", Term::Binary(vec![7])),
        ("<<<<7>>:'all'/binary>>.", Term::Binary(vec![7])),
        ("<<<<7:4>>:all/bits>>.", bitstring(&[0b0111_0000], 4)),
        ("<<<<1,2>>:all/binary-unit:16>>.", Term::Binary(vec![1, 2])),
        (
            "{<<<<1>>/binary>>, [<<<<2>>/binary>>]}.",
            Term::Tuple(vec![
                Term::Binary(vec![1]),
                Term::List {
                    elements: vec![Term::Binary(vec![2])],
                    tail: Box::new(Term::Nil),
                },
            ]),
        ),
    ]);
    assert_refuses(&[
        "<<<<1,2>>>>.",
        "<<<<1:3>>/binary>>.",
        "<<<<1>>:2/binary>>.",
        "<<<<1,2>>:17/bits>>.",
        "<<<<1:4>>/binary-unit:3>>.",
        "<<<<1>>/bits-bytes>>.",
        "<<<<1>>/integer>>.",
        "<<<<1>>/utf8>>.",
        "<<1/binary>>.",
        "<<\"a\"/binary>>.",
        "<<<<7:4>>:all/binary>>.",
        "<<1:all>>.",
        "<<1.0:all/float>>.",
        "<<65:all/utf8>>.",
        "<<\"a\":all/binary>>.",
        "<<\"\":all/binary>>.",
    ]);
}

#[test]
fn deeply_nested_binaries_do_not_use_the_native_stack() {
    let depth = 100_000;
    let mut source = "<<".repeat(depth);
    source.push_str("7>>");
    source.push_str(&"/binary>>".repeat(depth - 1));
    source.push('.');
    assert_eq!(parse_term(source.as_bytes()), Ok(Term::Binary(vec![7])));
}

#[test]
fn specifiers_may_be_quoted_and_may_repeat_an_equal_value() {
    assert_consults(&[
        ("<<1:8/'integer'>>.", Term::Binary(vec![1])),
        ("<<1:8/'little'-'unit':1>>.", Term::Binary(vec![1])),
        ("<<1:8/'unit':2>>.", Term::Binary(vec![0, 1])),
        ("<<15:4/unit:2-unit:2>>.", Term::Binary(vec![15])),
        ("<<1:8/unit:1-unit:1>>.", Term::Binary(vec![1])),
        ("<<1:8/unit:16#2>>.", Term::Binary(vec![0, 1])),
        ("<<1:8/big-big>>.", Term::Binary(vec![1])),
        ("<<1:8/signed-signed>>.", Term::Binary(vec![1])),
        ("<<1:8/integer-integer>>.", Term::Binary(vec![1])),
        ("<<-1:8/'signed'>>.", Term::Binary(vec![255])),
    ]);
    assert_refuses(&["<<15:4/unit:2-unit:3>>.", "<<$a:8/'utf8'>>."]);
}

#[test]
fn a_size_is_any_literal_integer_expression() {
    let mut ninety_seven_bits = vec![0; 12];
    ninety_seven_bits.push(0b1000_0000);
    assert_consults(&[
        ("<<1:(8)>>.", Term::Binary(vec![1])),
        ("<<1:((8))>>.", Term::Binary(vec![1])),
        ("<<1:(+8)>>.", Term::Binary(vec![1])),
        ("<<1:(+ 8)>>.", Term::Binary(vec![1])),
        ("<<1:(8)/unit:2>>.", Term::Binary(vec![0, 1])),
        ("<<1:16#10>>.", Term::Binary(vec![0, 1])),
        ("<<1:2#1000>>.", Term::Binary(vec![1])),
        ("<<1:(16#8)>>.", Term::Binary(vec![1])),
        ("<<1:$\\b>>.", Term::Binary(vec![1])),
        ("<<1:$a>>.", bitstring(&ninety_seven_bits, 1)),
        ("<<1:(+(8))>>.", Term::Binary(vec![1])),
        ("<<1:((+8))>>.", Term::Binary(vec![1])),
        ("<<1:(+($a))>>.", bitstring(&ninety_seven_bits, 1)),
        ("<<1:(-0)>>.", Term::Binary(vec![])),
        ("<<1:(- 0)>>.", Term::Binary(vec![])),
    ]);
    assert_refuses(&[
        "<<1:(-8)>>.",
        "<<1:(- 8)>>.",
        "<<1:(-(8))>>.",
        "<<1:-8>>.",
        "<<1:+8>>.",
        "<<1:-0>>.",
        "<<1:+(8)>>.",
        "<<1:-(0)>>.",
        "<<1:(+ +8)>>.",
        "<<1:(+(undefined))>>.",
    ]);
    // Arithmetic is not a literal; the parser stops at the operator.
    assert!(parse_term(b"<<1:(8 + 0)>>.").is_err());
}

#[test]
fn undefined_is_the_explicit_size_of_a_utf_segment() {
    assert_consults(&[
        (
            "<<65:undefined/utf8,65:undefined/utf16,65:undefined/utf32>>.",
            Term::Binary(vec![65, 0, 65, 0, 0, 0, 65]),
        ),
        (
            "<<65:undefined/utf16-little,65:undefined/utf32-signed-little>>.",
            Term::Binary(vec![65, 0, 65, 0, 0, 0]),
        ),
        ("<<$a:undefined/utf8>>.", Term::Binary(b"a".to_vec())),
        ("<<\"a\":undefined/utf8>>.", Term::Binary(b"a".to_vec())),
        ("<<65:(undefined)/utf8>>.", Term::Binary(b"A".to_vec())),
        ("<<65:'undefined'/utf8>>.", Term::Binary(b"A".to_vec())),
    ]);
    assert_refuses(&["<<65:8/utf8>>.", "<<1:undefined>>.", "<<\"a\":undefined>>."]);
}

#[test]
fn a_string_is_one_field_per_character() {
    // `"ab"` in two 524,288-bit fields fills the segment cap exactly.
    let mut two_wide_fields = vec![0; 1 << 17];
    two_wide_fields[(1 << 16) - 1] = b'a';
    two_wide_fields[(1 << 17) - 1] = b'b';
    assert_consults(&[
        ("<<\"AB\"/integer>>.", Term::Binary(vec![65, 66])),
        ("<<\"AB\":16/integer>>.", Term::Binary(vec![0, 65, 0, 66])),
        ("<<\"AB\":16/float>>.", Term::Binary(vec![84, 16, 84, 32])),
        ("<<\"AB\":4>>.", Term::Binary(vec![18])),
        (
            "<<\"AB\"/float>>.",
            Term::Binary(vec![64, 80, 64, 0, 0, 0, 0, 0, 64, 80, 128, 0, 0, 0, 0, 0]),
        ),
        (
            "<<\"AB\":32/float>>.",
            Term::Binary(vec![66, 130, 0, 0, 66, 132, 0, 0]),
        ),
        ("<<\"AB\"/utf16-little>>.", Term::Binary(vec![65, 0, 66, 0])),
        ("<<\"AB\":8/unit:2>>.", Term::Binary(vec![0, 65, 0, 66])),
        ("<<\"\\x{100}a\">>.", Term::Binary(vec![0, 97])),
        ("<<\"\\x{100}a\":16>>.", Term::Binary(vec![1, 0, 0, 97])),
        ("<<\"\":16/integer>>.", Term::Binary(vec![])),
        ("<<\"\"/float>>.", Term::Binary(vec![])),
        ("<<\"\":7/integer>>.", Term::Binary(vec![])),
        ("<<\"A\" \"B\":16>>.", Term::Binary(vec![0, 65, 0, 66])),
        ("<<\"A\" \"B\">>.", Term::Binary(b"AB".to_vec())),
        ("<<\"A\" \"B\"/utf16>>.", Term::Binary(vec![0, 65, 0, 66])),
        (
            "<<\"A\"  \"B\", \"C\" \"D\":4>>.",
            Term::Binary(b"AB4".to_vec()),
        ),
        ("<<\"\" \"\":16/integer>>.", Term::Binary(vec![])),
        ("<<\"A\":9/little>>.", bitstring(&[65, 0], 1)),
        ("<<\"ab\":524288>>.", Term::Binary(two_wide_fields)),
        ("<<\"AB\":12/little>>.", Term::Binary(vec![65, 4, 32])),
    ]);
    // An empty string still validates its field.
    assert_refuses(&[
        "<<\"AB\"/binary>>.",
        "<<\"AB\"/bits>>.",
        "<<\"\"/binary>>.",
        "<<\"\":7/float>>.",
        "<<\"a\":7/float>>.",
        "<<\"a\"/utf8-unit:8>>.",
        "<<\"\" \"\"/binary>>.",
    ]);
    // The segment cap counts every character's field: two 524,289-bit fields
    // pass the per-field check but not the segment's.
    assert_eq!(
        parse_term(b"<<\"ab\":524289>>.").unwrap_err().kind,
        ParseErrorKind::BinarySegmentTooLarge {
            bits: 1_048_578,
            limit: 1 << 20,
        }
    );
    assert_eq!(
        parse_term(b"<<\"ab\":1048576>>.").unwrap_err().kind,
        ParseErrorKind::BinarySegmentTooLarge {
            bits: 2_097_152,
            limit: 1 << 20,
        }
    );
}

#[test]
fn half_floats_round_the_double_once() {
    // Each value lies just off a binary16 tie that it reaches only when first
    // narrowed to `f32`, so rounding twice lands on the even neighbour while
    // OTP rounds once. Expected bytes are file:consult results on the pinned
    // OTP.
    assert_consults(&[
        ("<<1.00048828125:16/float>>.", Term::Binary(vec![60, 0])),
        (
            "<<1.0004882812500002:16/float>>.",
            Term::Binary(vec![60, 1]),
        ),
        (
            "<<2049.0000000000005:16/float>>.",
            Term::Binary(vec![104, 1]),
        ),
        (
            "<<2.9802322387695312e-8:16/float>>.",
            Term::Binary(vec![0, 0]),
        ),
        (
            "<<2.980232238772242e-8:16/float>>.",
            Term::Binary(vec![0, 1]),
        ),
        (
            "<<8.940696716308594e-8:16/float>>.",
            Term::Binary(vec![0, 2]),
        ),
        (
            "<<8.94069671630834e-8:16/float>>.",
            Term::Binary(vec![0, 1]),
        ),
        (
            "<<65519.99999999999:16/float>>.",
            Term::Binary(vec![123, 255]),
        ),
        ("<<65520.0:16/float>>.", Term::Binary(vec![124, 0])),
        ("<<0.1:16/float>>.", Term::Binary(vec![46, 102])),
        (
            "<<-0.333333333333333:16/float>>.",
            Term::Binary(vec![181, 85]),
        ),
        ("<<3.0e-5:16/float>>.", Term::Binary(vec![1, 247])),
        ("<<1.0e-300:16/float>>.", Term::Binary(vec![0, 0])),
    ]);
}

#[test]
fn little_endian_fields_put_whole_low_bytes_first_then_the_remaining_bits() {
    let mut wide = vec![1];
    wide.extend([0; 15]);
    let mut wide_130 = wide.clone();
    wide.push(1);
    wide_130.push(0b0100_0000);
    let mut cases = vec![
        ("<<300:12/little>>.", bitstring(&[44, 0b0001_0000], 4)),
        ("<<1023:10/little>>.", bitstring(&[255, 0b1100_0000], 2)),
        ("<<-2:12/little>>.", bitstring(&[254, 0b1111_0000], 4)),
        (
            "<<340282366920938463463374607431768211457:136/little>>.",
            Term::Binary(wide),
        ),
        (
            "<<340282366920938463463374607431768211457:130/little>>.",
            bitstring(&wide_130, 2),
        ),
    ];
    if cfg!(target_endian = "little") {
        cases.push(("<<4660:13/native>>.", bitstring(&[52, 0b1001_0000], 5)));
    }
    assert_consults(&cases);
}
