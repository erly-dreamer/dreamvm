//! Unit tests for string literals, char literals, and every escape sequence.

use rizer_erl_term::{Term, parse_term};

// ---------------------------------------------------------------------------
// String literals -> List of SmallIntegers (charlist form)
// ---------------------------------------------------------------------------

fn list_of_codepoints(cps: &[u32]) -> Term {
    if cps.is_empty() {
        return Term::Nil;
    }
    let elements = cps
        .iter()
        .map(|&cp| {
            if cp <= 255 {
                Term::SmallInteger(cp as u8)
            } else {
                Term::Integer(cp as i32)
            }
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

fn list_of_bytes(bytes: &[u8]) -> Term {
    list_of_codepoints(&bytes.iter().map(|&b| b as u32).collect::<Vec<_>>())
}

#[test]
fn string_empty() {
    assert_eq!(parse_term(b"\"\"."), Ok(Term::Nil));
}

#[test]
fn string_hello() {
    assert_eq!(parse_term(b"\"hello\"."), Ok(list_of_bytes(b"hello")));
}

#[test]
fn string_abc() {
    assert_eq!(parse_term(b"\"abc\"."), Ok(list_of_bytes(b"abc")));
}

#[test]
fn string_escape_n() {
    assert_eq!(parse_term(b"\"a\\nb\"."), Ok(list_of_bytes(b"a\nb")));
}

#[test]
fn string_escape_t() {
    assert_eq!(parse_term(b"\"a\\tb\"."), Ok(list_of_bytes(b"a\tb")));
}

#[test]
fn string_escape_r() {
    assert_eq!(parse_term(b"\"a\\rb\"."), Ok(list_of_bytes(b"a\rb")));
}

#[test]
fn string_escape_e_is_escape_27() {
    // `\e` is the OTP-defined escape for ESC (0x1B = 27).
    // See lib/stdlib/src/erl_scan.erl::escape_char/1.
    assert_eq!(parse_term(b"\"\\e\"."), Ok(list_of_bytes(b"\x1b")));
}

#[test]
fn string_escape_s_is_space_32() {
    // `\s` is the OTP-defined escape for SPC (0x20 = 32).
    assert_eq!(parse_term(b"\"a\\sb\"."), Ok(list_of_bytes(b"a b")));
}

#[test]
fn string_escape_d_is_delete_127() {
    // `\d` is the OTP-defined escape for DEL (0x7F = 127).
    assert_eq!(parse_term(b"\"\\d\"."), Ok(list_of_bytes(b"\x7f")));
}

#[test]
fn char_escape_e_is_27() {
    assert_eq!(parse_term(b"$\\e."), Ok(Term::SmallInteger(27)));
}

#[test]
fn char_escape_s_is_32() {
    assert_eq!(parse_term(b"$\\s."), Ok(Term::SmallInteger(32)));
}

#[test]
fn char_escape_d_is_127() {
    assert_eq!(parse_term(b"$\\d."), Ok(Term::SmallInteger(127)));
}

#[test]
fn string_escape_backslash() {
    assert_eq!(parse_term(b"\"a\\\\b\"."), Ok(list_of_bytes(b"a\\b")));
}

#[test]
fn string_escape_double_quote() {
    assert_eq!(parse_term(b"\"a\\\"b\"."), Ok(list_of_bytes(b"a\"b")));
}

#[test]
fn string_escape_hex_two_digit() {
    // \x41 = 'A' = 65
    assert_eq!(parse_term(b"\"\\x41\"."), Ok(list_of_bytes(b"A")));
}

#[test]
fn string_escape_hex_braced() {
    // \x{41} = 'A' = 65
    assert_eq!(parse_term(b"\"\\x{41}\"."), Ok(list_of_bytes(b"A")));
}

#[test]
fn string_escape_octal() {
    // \101 = 65 = 'A'
    assert_eq!(parse_term(b"\"\\101\"."), Ok(list_of_bytes(b"A")));
}

#[test]
fn string_escape_octal_377() {
    // \377 = codepoint 255 -> SmallInteger(255)
    assert_eq!(parse_term(b"\"\\377\"."), Ok(list_of_codepoints(&[255])));
}

#[test]
fn string_escape_control_a() {
    // \^A = control-A = 1
    assert_eq!(parse_term(b"\"\\^A\"."), Ok(list_of_bytes(&[1u8])));
}

#[test]
fn string_escape_backspace() {
    // \b = 8
    assert_eq!(parse_term(b"\"\\b\"."), Ok(list_of_bytes(&[8u8])));
}

#[test]
fn string_escape_form_feed() {
    // \f = 12
    assert_eq!(parse_term(b"\"\\f\"."), Ok(list_of_bytes(&[12u8])));
}

#[test]
fn string_escape_vertical_tab() {
    // \v = 11
    assert_eq!(parse_term(b"\"\\v\"."), Ok(list_of_bytes(&[11u8])));
}

// ---------------------------------------------------------------------------
// Char literals
// ---------------------------------------------------------------------------

#[test]
fn char_literal_a() {
    assert_eq!(parse_term(b"$a."), Ok(Term::SmallInteger(97)));
}

#[test]
fn char_literal_space() {
    assert_eq!(parse_term(b"$ ."), Ok(Term::SmallInteger(32)));
}

#[test]
fn char_literal_newline_escape() {
    assert_eq!(parse_term(b"$\\n."), Ok(Term::SmallInteger(10)));
}

#[test]
fn char_literal_tab_escape() {
    assert_eq!(parse_term(b"$\\t."), Ok(Term::SmallInteger(9)));
}

#[test]
fn char_literal_backslash() {
    assert_eq!(parse_term(b"$\\\\."), Ok(Term::SmallInteger(92)));
}

#[test]
fn char_literal_single_quote() {
    assert_eq!(parse_term(b"$\\'."), Ok(Term::SmallInteger(39)));
}

#[test]
fn char_literal_hex() {
    // $\x41 = 65
    assert_eq!(parse_term(b"$\\x41."), Ok(Term::SmallInteger(65)));
}

#[test]
fn char_literal_octal() {
    // $\101 = 65
    assert_eq!(parse_term(b"$\\101."), Ok(Term::SmallInteger(65)));
}

#[test]
fn char_literal_255() {
    // $\377 = 255
    assert_eq!(parse_term(b"$\\377."), Ok(Term::SmallInteger(255)));
}

// ---------------------------------------------------------------------------
// Adjacent string literal concatenation (F-0001)
// OTP erl_parse.yrl:619-621: `strings -> string strings : '$1' ++ '$2'`
// ---------------------------------------------------------------------------

#[test]
fn string_adjacent_concat_two() {
    // "abc" "def" -> "abcdef" (charlist [97,98,99,100,101,102])
    assert_eq!(
        parse_term(b"\"abc\" \"def\"."),
        Ok(list_of_bytes(b"abcdef"))
    );
}

#[test]
fn string_adjacent_concat_three() {
    // "a" "b" "c" -> "abc"
    assert_eq!(parse_term(b"\"a\" \"b\" \"c\"."), Ok(list_of_bytes(b"abc")));
}

#[test]
fn string_adjacent_empty_lhs() {
    // "" "hello" -> "hello"
    assert_eq!(parse_term(b"\"\" \"hello\"."), Ok(list_of_bytes(b"hello")));
}

// ---------------------------------------------------------------------------
// Control character escapes: \^X
// ---------------------------------------------------------------------------

#[test]
fn char_ctrl_a() {
    // $\^A = 1
    assert_eq!(parse_term(b"$\\^A."), Ok(Term::SmallInteger(1)));
}

#[test]
fn char_ctrl_at() {
    // $\^@ = 0
    assert_eq!(parse_term(b"$\\^@."), Ok(Term::SmallInteger(0)));
}

#[test]
fn char_ctrl_question_is_del() {
    // $\^? = 127 (DEL) -- OTP erl_scan.erl::caret_char_code/1 special case
    assert_eq!(parse_term(b"$\\^?."), Ok(Term::SmallInteger(127)));
}

#[test]
fn string_ctrl_question_is_del() {
    // "\^?" = [127] -- same OTP special case in string context
    assert_eq!(parse_term(b"\"\\^?\"."), Ok(list_of_bytes(&[127u8])));
}
