//! Unit tests for atom parsing: bare atoms, single-quoted atoms, escape sequences.

use erly_etf::consult::{ParseErrorKind, Term, parse_term};
use erly_symbols::Atom;

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

#[test]
fn bare_atom_foo() {
    assert_eq!(parse_term(b"foo."), Ok(atom("foo")));
}

#[test]
fn bare_atom_ok() {
    assert_eq!(parse_term(b"ok."), Ok(atom("ok")));
}

#[test]
fn bare_atom_with_digits_and_underscore() {
    assert_eq!(parse_term(b"hello_world123."), Ok(atom("hello_world123")));
}

#[test]
fn bare_atom_with_at_sign() {
    assert_eq!(parse_term(b"foo@bar."), Ok(atom("foo@bar")));
}

#[test]
fn bare_atom_true_false() {
    assert_eq!(parse_term(b"true."), Ok(atom("true")));
    assert_eq!(parse_term(b"false."), Ok(atom("false")));
}

#[test]
fn quoted_atom_empty() {
    assert_eq!(parse_term(b"''."), Ok(atom("")));
}

#[test]
fn quoted_atom_with_space() {
    assert_eq!(parse_term(b"'Hello World'."), Ok(atom("Hello World")));
}

#[test]
fn quoted_atom_with_single_quote_escape() {
    // 'it\'s' -> atom "it's"
    assert_eq!(parse_term(b"'it\\'s'."), Ok(atom("it's")));
}

#[test]
fn quoted_atom_with_backslash_escape() {
    // 'a\\b' -> atom "a\b"
    assert_eq!(parse_term(b"'a\\\\b'."), Ok(atom("a\\b")));
}

#[test]
fn quoted_atom_escape_n() {
    assert_eq!(parse_term(b"'a\\nb'."), Ok(atom("a\nb")));
}

#[test]
fn quoted_atom_escape_t() {
    assert_eq!(parse_term(b"'a\\tb'."), Ok(atom("a\tb")));
}

#[test]
fn quoted_atom_escape_r() {
    assert_eq!(parse_term(b"'a\\rb'."), Ok(atom("a\rb")));
}

#[test]
fn quoted_atom_escape_b() {
    // \b = backspace = 8
    assert_eq!(parse_term(b"'a\\bb'."), Ok(atom("a\x08b")));
}

#[test]
fn quoted_atom_escape_f() {
    // \f = form feed = 12
    assert_eq!(parse_term(b"'a\\fb'."), Ok(atom("a\x0cb")));
}

#[test]
fn quoted_atom_escape_v() {
    // \v = vertical tab = 11
    assert_eq!(parse_term(b"'a\\vb'."), Ok(atom("a\x0bb")));
}

#[test]
fn quoted_atom_escape_hex_two_digit() {
    // \x41 = 'A'
    assert_eq!(parse_term(b"'\\x41'."), Ok(atom("A")));
}

#[test]
fn quoted_atom_escape_hex_brace() {
    // \x{1F600} is the grinning face emoji, but atoms must be valid UTF-8.
    // Test with a simple ASCII codepoint: \x{41} = 'A'
    assert_eq!(parse_term(b"'\\x{41}'."), Ok(atom("A")));
}

#[test]
fn quoted_atom_escape_octal() {
    // \101 = 'A' (octal 101 = 65 decimal)
    assert_eq!(parse_term(b"'\\101'."), Ok(atom("A")));
}

#[test]
fn quoted_atom_escape_control() {
    // \^A = control-A = 1
    assert_eq!(parse_term(b"'\\^A'."), Ok(atom("\x01")));
}

#[test]
fn quoted_atom_uppercase_start() {
    // 'Hello' must be quoted since it starts uppercase
    assert_eq!(parse_term(b"'Hello'."), Ok(atom("Hello")));
}

#[test]
fn atom_too_long_rejected() {
    // 256 single-byte chars -> 256 characters -> rejected (cap is 255 chars)
    let long: Vec<u8> = std::iter::once(b'\'')
        .chain(std::iter::repeat_n(b'a', 256))
        .chain(std::iter::once(b'\''))
        .chain(std::iter::once(b'.'))
        .collect();
    let err = parse_term(&long).unwrap_err();
    assert!(matches!(err.kind, ParseErrorKind::AtomTooLong { .. }));
}

#[test]
fn atom_256_bytes_128_chars_accepted() {
    // F-0005: 128 multi-byte UTF-8 chars (2 bytes each = 256 bytes total)
    // should be accepted because the cap is 255 *characters*, not bytes.
    // U+00E9 (é) encodes as 2 bytes in UTF-8.
    let name: String = "\u{00E9}".repeat(128); // 128 chars, 256 bytes
    assert!(name.len() == 256, "sanity: 256 bytes");
    assert!(name.chars().count() == 128, "sanity: 128 chars");
    let src = format!("'{name}'.");
    let result = parse_term(src.as_bytes());
    assert!(
        result.is_ok(),
        "128 multi-byte chars should be accepted (under 255-char cap), got {result:?}"
    );
}

#[test]
fn atom_256_single_byte_chars_rejected() {
    // F-0005: 256 single-byte chars -> 256 characters -> rejected.
    let name: String = "a".repeat(256);
    let src = format!("'{name}'.");
    let err = parse_term(src.as_bytes()).unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::AtomTooLong { .. }),
        "256 single-byte chars should be rejected, got {err:?}"
    );
}

#[test]
fn unquoted_atom_too_long_rejected() {
    // `lex_atom` (unquoted) does not apply the 255-character cap -- only
    // `lex_quoted_atom` does -- so the cap is enforced one layer up, by
    // `Atom::from_utf8` in `parse_atom_term`. Both spellings report the same
    // ParseErrorKind with the same detail shape.
    let name: String = "a".repeat(256);
    let src = format!("{name}.");
    let err = parse_term(src.as_bytes()).unwrap_err();
    let ParseErrorKind::AtomTooLong { detail } = &err.kind else {
        panic!("expected AtomTooLong, got {err:?}");
    };
    assert!(
        detail.ends_with("is 256 characters, max 255"),
        "detail was {detail:?}"
    );
}

#[test]
fn unquoted_atom_over_255_bytes_under_255_chars_accepted() {
    // The cap is on characters, not bytes. A bare atom must start with an
    // ASCII lowercase letter, but `lex_atom` accepts any Unicode alphanumeric
    // after that, so `a` plus 200 two-byte characters is 201 characters in
    // 401 bytes -- well over a byte cap, well under the character cap.
    let name: String = format!("a{}", "\u{00E9}".repeat(200));
    assert!(name.len() == 401, "sanity: 401 bytes");
    assert!(name.chars().count() == 201, "sanity: 201 chars");
    let src = format!("{name}.");
    let result = parse_term(src.as_bytes());
    assert!(result.is_ok(), "expected accept, got {result:?}");
}

#[test]
fn unterminated_quoted_atom() {
    let err = parse_term(b"'hello.").unwrap_err();
    assert!(matches!(err.kind, ParseErrorKind::UnterminatedAtom));
}

#[test]
fn reserved_keyword_atoms_round_trip_via_quoted_form() {
    // Reserved keywords must be quoted in source. The parser accepts
    // the quoted form; the printer must emit the quoted form back.
    // Locks the bug fix from the atom-quoting consolidation: prior to
    // 43d653c erly-erl-term's needs_quoting predicate did not check
    // reserved words, which would have produced un-reparseable output.
    use erly_etf::consult::print_term;
    for kw in ["case", "xor", "fun", "end", "receive"] {
        let parsed = parse_term(format!("'{kw}'.").as_bytes())
            .unwrap_or_else(|e| panic!("parse failed for '{kw}': {e}"));
        // Print and re-parse: the printed form must round-trip.
        let printed = print_term(&parsed);
        assert!(
            printed.starts_with('\''),
            "reserved keyword `{kw}` must be quoted in printed output, got: {printed}"
        );
        let with_dot = format!("{printed}.");
        let reparsed = parse_term(with_dot.as_bytes())
            .unwrap_or_else(|e| panic!("re-parse failed for `{kw}`: {e}"));
        assert_eq!(reparsed, parsed, "round-trip changed value for `{kw}`");
    }
}
