//! Unit tests for integer and float parsing: boundaries, bases, signs, bignums.

use rizer_erl_term::{Term, parse_term, print_term};
use rizer_etf::Sign;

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
    let term = Term::BigInt(rizer_etf::BigInt {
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
    let term = Term::BigInt(rizer_etf::BigInt {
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
    assert!(matches!(t, Term::Float(_)));
}

#[test]
fn float_scientific_negative_exp() {
    let t = parse_term(b"1.5e-3.").unwrap();
    assert!(matches!(t, Term::Float(_)));
}

#[test]
fn float_negative_zero_preserved() {
    let t = parse_term(b"-0.0.").unwrap();
    if let Term::Float(f) = t {
        // Sign bit should be set for -0.0
        assert!(f.value().is_sign_negative());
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
// Prefix `+` operator (F-0002, F-0004)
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
// Prefix `-` with whitespace (F-0003, F-0004)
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
