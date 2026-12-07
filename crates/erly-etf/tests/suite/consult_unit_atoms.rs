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
    // Braced hex escape form: \x{41} = 'A'.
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
fn atom_256_single_byte_chars_rejected() {
    // 256 single-byte chars -> 256 characters -> rejected.
    let name: String = "a".repeat(256);
    let src = format!("'{name}'.");
    let err = parse_term(src.as_bytes()).unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::AtomTooLong { .. }),
        "256 single-byte chars should be rejected, got {err:?}"
    );
}

#[test]
fn atom_256_bytes_128_chars_accepted() {
    // The quoted-atom cap is on characters, not bytes: 128 two-byte
    // characters are 256 bytes, still under the 255-character cap.
    // U+00E9 (é) encodes as 2 bytes in UTF-8. The parsed value must be
    // the full 128-character name; byte truncation would differ.
    let name: String = "\u{00E9}".repeat(128);
    assert!(name.len() == 256, "sanity: 256 bytes");
    assert!(name.chars().count() == 128, "sanity: 128 chars");
    let src = format!("'{name}'.");
    assert_eq!(
        parse_term(src.as_bytes()),
        Ok(atom(&name)),
        "expected the full 128-character quoted atom, byte truncation would differ"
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
    assert_eq!(
        parse_term(src.as_bytes()),
        Ok(atom(&name)),
        "expected the full 201-character atom, byte truncation would differ"
    );
}

#[test]
fn unterminated_quoted_atom() {
    let err = parse_term(b"'hello.").unwrap_err();
    assert!(matches!(err.kind, ParseErrorKind::UnterminatedAtom));
}

#[test]
fn reserved_keyword_atoms_round_trip_via_quoted_form() {
    // Reserved keywords must be quoted in source. This fixture covers the
    // quoted form only: the parser accepts it, and the printer must emit
    // the quoted form back so the printed output re-parses.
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

/// Every `erl_scan` reserved word is a keyword token, not an atom, so a
/// bare one is a syntax error (OTP 29.1.2 `file:consult` answers
/// `{error, {1, erl_parse, ["syntax error before: ", ...]}}`); the quoted
/// spelling is the atom.
#[test]
fn bare_reserved_words_are_rejected_and_quoted_ones_are_atoms() {
    for word in [
        "after", "and", "andalso", "band", "begin", "bnot", "bor", "bsl", "bsr", "bxor", "case",
        "catch", "cond", "div", "else", "end", "if", "let", "maybe", "not", "of", "or", "orelse",
        "receive", "rem", "try", "when", "xor",
    ] {
        for src in [format!("{word}."), format!("{{a, {word}}}.")] {
            let err = parse_term(src.as_bytes()).unwrap_err();
            assert!(
                matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
                "bare `{word}` in {src:?} must be a syntax error, got {err:?}"
            );
        }
        assert_eq!(parse_term(format!("'{word}'.").as_bytes()), Ok(atom(word)));
    }
    // A reserved word as a prefix of a longer name is an ordinary atom.
    assert_eq!(parse_term(b"case_x."), Ok(atom("case_x")));
}
