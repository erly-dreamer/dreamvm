//! Unit tests for atom parsing: bare atoms, single-quoted atoms, escape sequences.

use rizer_erl_term::{ParseErrorKind, Term, parse_term};
use rizer_symbols::Atom;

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
    // Atom name longer than 255 bytes
    let long: Vec<u8> = std::iter::once(b'\'')
        .chain(std::iter::repeat_n(b'a', 256))
        .chain(std::iter::once(b'\''))
        .chain(std::iter::once(b'.'))
        .collect();
    let err = parse_term(&long).unwrap_err();
    assert!(matches!(err.kind, ParseErrorKind::AtomTooLong { .. }));
}

#[test]
fn unterminated_quoted_atom() {
    let err = parse_term(b"'hello.").unwrap_err();
    assert!(matches!(err.kind, ParseErrorKind::UnterminatedAtom));
}
