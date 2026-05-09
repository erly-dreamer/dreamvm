//! Unit tests for binary segments: integer, string, /utf8, explicit-size.

use rizer_erl_term::{ParseErrorKind, Term, parse_term};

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
    let err = parse_term(b"<<1.0/float>>.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment, got {err:?}"
    );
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
