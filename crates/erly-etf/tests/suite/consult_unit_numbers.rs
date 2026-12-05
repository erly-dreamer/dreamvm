//! Unit tests for integer and float parsing: boundaries, bases, signs, bignums.

use erly_etf::consult::{ParseErrorKind, Term, parse_term, print_term};
use erly_etf::{BigInt, Sign};

// ---------------------------------------------------------------------------
// SmallInteger: 0..=255
// ---------------------------------------------------------------------------

#[test]
fn integer_zero() {
    assert_eq!(parse_term(b"0."), Ok(Term::SmallInteger(0)));
}

#[test]
fn integer_42() {
    assert_eq!(parse_term(b"42."), Ok(Term::SmallInteger(42)));
}

#[test]
fn integer_255_boundary() {
    assert_eq!(parse_term(b"255."), Ok(Term::SmallInteger(255)));
}

// ---------------------------------------------------------------------------
// Integer: i32 range outside 0..=255
// ---------------------------------------------------------------------------

#[test]
fn integer_256_first_above_small() {
    assert_eq!(parse_term(b"256."), Ok(Term::Integer(256)));
}

#[test]
fn integer_minus_1() {
    assert_eq!(parse_term(b"-1."), Ok(Term::Integer(-1)));
}

#[test]
fn integer_i32_max() {
    assert_eq!(parse_term(b"2147483647."), Ok(Term::Integer(i32::MAX)));
}

#[test]
fn integer_i32_min() {
    assert_eq!(parse_term(b"-2147483648."), Ok(Term::Integer(i32::MIN)));
}

// ---------------------------------------------------------------------------
// BigInt: outside i32 range
// ---------------------------------------------------------------------------

#[test]
fn integer_i32_max_plus_1_is_bigint() {
    let t = parse_term(b"2147483648.").unwrap();
    assert!(matches!(t, Term::BigInt(_)), "expected BigInt, got {t:?}");
    if let Term::BigInt(b) = &t {
        assert_eq!(b.sign, Sign::Positive);
        // 2147483648 = 0x80000000 -> little-endian = [0x00, 0x00, 0x00, 0x80]
        assert_eq!(b.digits, vec![0x00, 0x00, 0x00, 0x80]);
    }
}

#[test]
fn integer_i32_min_minus_1_is_bigint() {
    let t = parse_term(b"-2147483649.").unwrap();
    assert!(matches!(t, Term::BigInt(_)), "expected BigInt, got {t:?}");
    if let Term::BigInt(b) = &t {
        assert_eq!(b.sign, Sign::Negative);
    }
}

#[test]
fn integer_large_positive_bignum() {
    assert!(matches!(
        parse_term(b"5000000000.").unwrap(),
        Term::BigInt(_)
    ));
}

#[test]
fn integer_large_negative_bignum() {
    assert!(matches!(
        parse_term(b"-5000000000.").unwrap(),
        Term::BigInt(_)
    ));
}

// ---------------------------------------------------------------------------
// Base-prefixed integers
// ---------------------------------------------------------------------------

#[test]
fn integer_hex() {
    // 16#FF = 255 -> SmallInteger
    assert_eq!(parse_term(b"16#FF."), Ok(Term::SmallInteger(255)));
}

#[test]
fn integer_hex_lowercase() {
    assert_eq!(parse_term(b"16#ff."), Ok(Term::SmallInteger(255)));
}

#[test]
fn integer_hex_256() {
    // 16#100 = 256 -> Integer
    assert_eq!(parse_term(b"16#100."), Ok(Term::Integer(256)));
}

#[test]
fn integer_binary() {
    // 2#101010 = 42
    assert_eq!(parse_term(b"2#101010."), Ok(Term::SmallInteger(42)));
}

#[test]
fn integer_octal() {
    // 8#377 = 255
    assert_eq!(parse_term(b"8#377."), Ok(Term::SmallInteger(255)));
}

#[test]
fn integer_base36() {
    // 36#z = 35
    assert_eq!(parse_term(b"36#z."), Ok(Term::SmallInteger(35)));
}

#[test]
fn integer_negative_hex() {
    // -16#FF = -255
    assert_eq!(parse_term(b"-16#FF."), Ok(Term::Integer(-255)));
}

#[test]
fn integer_negative_hex_i64_min_magnitude() {
    // -16#8000000000000000 = -(2^63) = i64::MIN -- magnitude fits in i128.
    let t = parse_term(b"-16#8000000000000000.").unwrap();
    assert!(matches!(t, Term::BigInt(_)), "expected BigInt, got {t:?}");
    if let Term::BigInt(b) = &t {
        assert_eq!(b.sign, Sign::Negative);
        // magnitude = 2^63: little-endian = [0,0,0,0,0,0,0,0x80]
        assert_eq!(
            b.digits,
            vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80]
        );
    }
}

// ---------------------------------------------------------------------------
// i128 boundary round-trips (regression)
// ---------------------------------------------------------------------------

#[test]
fn bigint_i128_min_round_trips() {
    // i128::MIN = -2^127. print_term must emit decimal, not hex fallback.
    // parse_term must accept the decimal magnitude (2^127) for a negative value.
    let digits: Vec<u8> = {
        let mut v = vec![0u8; 15];
        v.push(0x80); // LE: 0x80 << 120 = 2^127
        v
    };
    let term = Term::BigInt(erly_etf::BigInt {
        sign: Sign::Negative,
        digits,
    });
    let printed = print_term(&term);
    // Must NOT contain "16#" -- the hex fallback path is wrong for this case.
    assert!(
        !printed.contains("16#"),
        "print_term emitted hex fallback for i128::MIN: {printed}"
    );
    // Must round-trip. parse_term expects a trailing period.
    let with_period = format!("{printed}.");
    let reparsed = parse_term(with_period.as_bytes()).expect("round-trip failed");
    assert_eq!(reparsed, term, "round-trip mismatch: printed={printed}");
}

#[test]
fn bigint_i128_max_round_trips() {
    // i128::MAX = 2^127 - 1. Should already work but confirm.
    // i128::MAX = 2^127 - 1: bytes 0..14 = 0xFF, byte 15 = 0x7F
    let digits: Vec<u8> = {
        let mut v = vec![0xFFu8; 15];
        v.push(0x7F);
        v
    };
    let term = Term::BigInt(erly_etf::BigInt {
        sign: Sign::Positive,
        digits,
    });
    let printed = print_term(&term);
    assert!(
        !printed.contains("16#"),
        "print_term emitted hex fallback for i128::MAX: {printed}"
    );
    let with_period = format!("{printed}.");
    let reparsed = parse_term(with_period.as_bytes()).expect("round-trip failed");
    assert_eq!(reparsed, term, "round-trip mismatch: printed={printed}");
}

// ---------------------------------------------------------------------------
// Floats
// ---------------------------------------------------------------------------

#[test]
fn float_basic() {
    let t = parse_term(b"4.25.").unwrap();
    if let Term::Float(f) = t {
        assert!((f.value() - 4.25).abs() < 1e-10);
    } else {
        panic!("expected Float, got {t:?}");
    }
}

#[test]
fn float_zero() {
    let t = parse_term(b"0.0.").unwrap();
    assert!(matches!(t, Term::Float(_)));
}

#[test]
fn float_negative() {
    let t = parse_term(b"-1.5.").unwrap();
    if let Term::Float(f) = t {
        assert!((f.value() - (-1.5)).abs() < 1e-10);
    } else {
        panic!("expected Float");
    }
}

#[test]
fn float_scientific() {
    let t = parse_term(b"1.5e10.").unwrap();
    if let Term::Float(f) = t {
        assert_eq!(f.value(), 1.5e10);
    } else {
        panic!("expected Float, got {t:?}");
    }
}

#[test]
fn float_scientific_negative_exp() {
    let t = parse_term(b"1.5e-3.").unwrap();
    if let Term::Float(f) = t {
        assert_eq!(f.value(), 1.5e-3);
    } else {
        panic!("expected Float, got {t:?}");
    }
}

#[test]
fn float_negative_zero_preserved() {
    let t = parse_term(b"-0.0.").unwrap();
    if let Term::Float(f) = t {
        // Zero magnitude AND the negative sign bit, i.e. exactly -0.0.
        assert_eq!(f.value(), 0.0, "magnitude must be zero");
        assert!(f.value().is_sign_negative(), "sign bit must be negative");
        assert_eq!(f.value().to_bits(), (-0.0f64).to_bits());
    } else {
        panic!("expected Float");
    }
}

#[test]
fn float_very_small() {
    let t = parse_term(b"1.0e-300.").unwrap();
    assert!(matches!(t, Term::Float(_)));
}

// ---------------------------------------------------------------------------
// Prefix `+` operator
// OTP erl_parse.yrl:1974-1976: `+Expr` normalises to the value itself.
// ---------------------------------------------------------------------------

#[test]
fn prefix_plus_integer() {
    // +42 -> 42
    assert_eq!(parse_term(b"+42."), Ok(Term::SmallInteger(42)));
}

#[test]
fn prefix_plus_float() {
    // +4.25 -> 4.25
    let t = parse_term(b"+4.25.").unwrap();
    if let Term::Float(f) = t {
        assert!((f.value() - 4.25).abs() < 1e-10);
    } else {
        panic!("expected Float, got {t:?}");
    }
}

#[test]
fn prefix_plus_char() {
    // +$a -> 97
    assert_eq!(parse_term(b"+$a."), Ok(Term::SmallInteger(97)));
}

// ---------------------------------------------------------------------------
// Prefix `-` with whitespace
// OTP erl_parse.yrl:1977-1979: `-Expr` negates the value.
// ---------------------------------------------------------------------------

#[test]
fn prefix_minus_with_space_integer() {
    // - 42 -> -42 (whitespace between - and operand)
    assert_eq!(parse_term(b"- 42."), Ok(Term::Integer(-42)));
}

#[test]
fn prefix_minus_with_two_spaces_float() {
    // -  4.25 -> -4.25
    let t = parse_term(b"-  4.25.").unwrap();
    if let Term::Float(f) = t {
        assert!((f.value() - (-4.25)).abs() < 1e-10);
    } else {
        panic!("expected Float, got {t:?}");
    }
}

#[test]
fn prefix_minus_char() {
    // -$a -> -97
    assert_eq!(parse_term(b"-$a."), Ok(Term::Integer(-97)));
}

#[test]
fn prefix_minus_no_space_still_works() {
    // -42 (no whitespace) must still produce -42 via the eager NegativeInteger
    // tokenizer path (regression guard).
    assert_eq!(parse_term(b"-42."), Ok(Term::Integer(-42)));
}

// ---------------------------------------------------------------------------
// Underscore digit separators
// OTP erl_scan.erl scan_number / scan_based_num: `_` is accepted (and
// stripped) between two digits in decimal, based, fraction, and exponent
// positions. `1_000.` scans as {ok,1000}.
// ---------------------------------------------------------------------------

#[test]
fn underscore_decimal() {
    // 1_000 -> 1000 (Integer, above the small range)
    assert_eq!(parse_term(b"1_000."), Ok(Term::Integer(1000)));
}

#[test]
fn underscore_multiple_groups() {
    // 1_000_000 -> 1000000
    assert_eq!(parse_term(b"1_000_000."), Ok(Term::Integer(1_000_000)));
}

#[test]
fn underscore_based_hex() {
    // 16#dead_beef -> 0xDEADBEEF == 3735928559, above i32::MAX so a positive
    // BigInt. Little-endian base-256 of 0xDEADBEEF is [0xEF, 0xBE, 0xAD, 0xDE].
    let t = parse_term(b"16#dead_beef.").unwrap();
    assert_eq!(
        t,
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xEF, 0xBE, 0xAD, 0xDE],
        })
    );
}

#[test]
fn underscore_fraction() {
    // 1_0.5_0 -> 10.50
    let t = parse_term(b"1_0.5_0.").unwrap();
    if let Term::Float(f) = t {
        assert!((f.value() - 10.5).abs() < 1e-12, "got {f:?}");
    } else {
        panic!("expected Float, got {t:?}");
    }
}

#[test]
fn underscore_exponent() {
    // 1.0e1_0 -> 1.0e10
    let t = parse_term(b"1.0e1_0.").unwrap();
    if let Term::Float(f) = t {
        assert!((f.value() - 1.0e10).abs() < 1.0, "got {f:?}");
    } else {
        panic!("expected Float, got {t:?}");
    }
}

#[test]
fn underscore_trailing_is_not_consumed() {
    // A `_` not between two digits is not part of the number, and a number
    // may not run into a name character either, so `1_` is one `BadInteger`
    // rather than the integer `1` followed by a `_`-started token. Pins the
    // error *kind*; the oracle's rejection corpus pins the position against
    // OTP (`erl_scan` answers `{illegal,integer}` at the literal's column).
    let err = parse_term(b"1_.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadInteger { .. }),
        "expected BadInteger, got {err:?}"
    );
}

#[test]
fn signed_literal_scan_error_reports_at_the_first_digit() {
    // OTP scans `-` as its own punctuation token, so a malformed signed
    // literal is an `{illegal,integer}` scan error at the digits' column,
    // not at the sign (`erl_scan:string("-12abc.", {1,1})` answers `{{1,2},
    // erl_scan, {illegal,integer}}` on OTP 29.1.2). Our lexer scans the
    // digits after the sign as its unit and blames the same position.
    let err = parse_term(b"-12abc.").unwrap_err();
    assert_eq!((err.line, err.col), (1, 2), "got {err:?}");
    assert!(
        matches!(err.kind, ParseErrorKind::BadInteger { .. }),
        "expected BadInteger, got {err:?}"
    );
}

#[test]
fn fused_negative_conversion_errors_report_at_the_digits() {
    // A fused negative literal whose digits fail conversion blames the
    // digits, not the sign: OTP scans `-` separately, so both
    // `erl_scan:string("-2#2.", {1,1})` (`{illegal,integer}`) and
    // `erl_scan:string("-1.0e999.", {1,1})` (`{illegal,float}`) answer at
    // `{1,2}` on OTP 29.1.2.
    let err = parse_term(b"-2#2.").unwrap_err();
    assert_eq!((err.line, err.col), (1, 2), "got {err:?}");
    assert!(
        matches!(err.kind, ParseErrorKind::BadInteger { .. }),
        "expected BadInteger, got {err:?}"
    );
    let err = parse_term(b"-1.0e999.").unwrap_err();
    assert_eq!((err.line, err.col), (1, 2), "got {err:?}");
    assert!(
        matches!(err.kind, ParseErrorKind::BadFloat { .. }),
        "expected BadFloat, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Arbitrary-precision source integers (beyond i128)
// OTP integers are arbitrary precision; `erl_scan` calls list_to_integer/1
// and only fails on system_limit, never a fixed-width overflow. 2^127 is
// above i128::MAX and must still parse into a BigInt.
// ---------------------------------------------------------------------------

#[test]
fn integer_above_i128_max_is_bigint() {
    // 170141183460469231731687303715884105728 == 2^127 (i128::MAX + 1).
    let t = parse_term(b"170141183460469231731687303715884105728.").unwrap();
    assert!(matches!(t, Term::BigInt(_)), "expected BigInt, got {t:?}");
    if let Term::BigInt(b) = &t {
        assert_eq!(b.sign, Sign::Positive);
        // 2^127 little-endian base-256: fifteen 0x00 bytes then 0x80.
        let mut expected = vec![0x00u8; 15];
        expected.push(0x80);
        assert_eq!(b.digits, expected);
    }
}

#[test]
fn integer_far_above_i128_is_bigint() {
    // 10^40 has 133 bits, well beyond i128. The magnitude must spell the
    // parsed decimal exactly, checked against num-bigint rather than the
    // crate's own printer, and the printer must round-trip the value.
    let t = parse_term(b"10000000000000000000000000000000000000000.").unwrap();
    assert!(matches!(t, Term::BigInt(_)), "expected BigInt, got {t:?}");
    if let Term::BigInt(b) = &t {
        assert_eq!(b.sign, Sign::Positive);
        let expected =
            num_bigint::BigInt::parse_bytes(b"10000000000000000000000000000000000000000", 10)
                .expect("reference value parses");
        assert_eq!(b.digits, expected.to_bytes_le().1);
    }
    let printed = print_term(&t);
    let reparsed = parse_term(format!("{printed}.").as_bytes()).expect("round-trip failed");
    assert_eq!(reparsed, t, "round-trip mismatch: printed={printed}");
}

#[test]
fn integer_below_i128_min_is_bigint() {
    // -(2^127) - 1 is below i128::MIN; must parse as a negative BigInt
    // whose magnitude spells the decimal exactly, and the printer must
    // round-trip the value.
    let t = parse_term(b"-170141183460469231731687303715884105729.").unwrap();
    assert!(matches!(t, Term::BigInt(_)), "expected BigInt, got {t:?}");
    if let Term::BigInt(b) = &t {
        assert_eq!(b.sign, Sign::Negative);
        let expected =
            num_bigint::BigInt::parse_bytes(b"170141183460469231731687303715884105729", 10)
                .expect("reference magnitude parses");
        assert_eq!(b.digits, expected.to_bytes_le().1);
    }
    let printed = print_term(&t);
    let reparsed = parse_term(format!("{printed}.").as_bytes()).expect("round-trip failed");
    assert_eq!(reparsed, t, "round-trip mismatch: printed={printed}");
}

#[test]
fn print_term_negative_zero_bigint_prints_without_sign() {
    // A negative sign over all-zero digits prints as untyped zero in the
    // decimal route and in padded shapes.
    let t = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![0],
    });
    assert_eq!(print_term(&t), "0");
    let padded = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![0; 17],
    });
    assert_eq!(print_term(&padded), "0");
    // A nonzero magnitude on padded storage prints its true decimal
    // value: the high zero digits are trimmed before the route choice,
    // so a value within u128 never takes the hex fallback.
    let mut high_zeros = vec![1u8];
    high_zeros.resize(17, 0);
    let padded_nonzero = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: high_zeros,
    });
    assert_eq!(print_term(&padded_nonzero), "-1");
    // Only a genuinely wide magnitude takes the hex fallback, with its
    // sign and no insignificant leading digits.
    let wide = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![0xFF; 17],
    });
    let mut expected = String::from("-16#");
    expected.push_str(&"FF".repeat(17));
    assert_eq!(print_term(&wide), expected);
}

#[test]
fn double_unary_signs_are_rejected_matching_otp() {
    for src in [
        b"- -42.".as_slice(),
        b"+ -42.".as_slice(),
        b"- -1.5.".as_slice(),
        b"+ -1.5.".as_slice(),
        b"+ +42.".as_slice(),
        b"- +42.".as_slice(),
    ] {
        let err = parse_term(src).expect_err(&format!(
            "{} must be rejected like OTP erl_parse:parse_term/1",
            String::from_utf8_lossy(src)
        ));
        assert!(
            matches!(
                err.kind,
                erly_etf::consult::ParseErrorKind::UnexpectedToken { .. }
            ),
            "expected UnexpectedToken for {}, got {:?}",
            String::from_utf8_lossy(src),
            err.kind
        );
    }
}
