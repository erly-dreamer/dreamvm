//! Unit tests for integer and float parsing: boundaries, bases, signs, bignums.

use rizer_erl_term::{Term, parse_term};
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
