//! Unit tests for string literals, char literals, and every escape sequence.

use erly_etf::consult::{Term, parse_term};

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
fn string_raw_crlf_keeps_both_codepoints() {
    // OTP keeps both characters of a raw \r\n inside a string literal
    // (erl_scan:string("\"a\r\nb\"") -> {string,1,"a\r\nb"} on OTP
    // 29.1.2); line accounting folds the pair, the content does not.
    let mut input = Vec::new();
    input.push(b'"');
    input.extend_from_slice(b"a\r\nb");
    input.push(b'"');
    input.push(b'.');
    assert_eq!(parse_term(&input), Ok(list_of_bytes(b"a\r\nb")));
}

#[test]
fn string_escape_before_raw_crlf_keeps_both_codepoints() {
    // OTP scans `"a\` + raw CR LF + `b"` to the string "a\r\nb" with all
    // four codepoints (probed on OTP 29.1.2): the lenient fallback
    // returns the CR and the folded LF stays in the literal.
    let mut input = Vec::new();
    input.push(b'"');
    input.extend_from_slice(b"a\\\r\nb");
    input.push(b'"');
    input.push(b'.');
    assert_eq!(parse_term(&input), Ok(list_of_bytes(b"a\r\nb")));
}

#[test]
fn quoted_atom_raw_crlf_keeps_both_codepoints() {
    let mut input = Vec::new();
    input.push(b'\'');
    input.extend_from_slice(b"a\r\nb");
    input.push(b'\'');
    input.push(b'.');
    let name = erly_symbols::Atom::from_utf8(b"a\r\nb").unwrap();
    assert_eq!(parse_term(&input), Ok(Term::Atom(name)));
}

#[test]
fn escape_with_nonscalar_char_rejected() {
    // OTP rejects a raw noncharacter placed after a backslash with
    // {illegal,character} (erl_scan 29.1.2 probe), the same rejection as
    // the same character outside an escape.
    use erly_etf::consult::ParseErrorKind;
    let mut input = Vec::new();
    input.push(b'"');
    input.push(b'\\');
    input.extend_from_slice(&[0xEF, 0xBF, 0xBE]); // U+FFFE
    input.push(b'"');
    input.push(b'.');
    let err = parse_term(&input).unwrap_err();
    assert!(
        matches!(
            err.kind,
            ParseErrorKind::IllegalCharacter { codepoint: 0xFFFE }
        ),
        "expected IllegalCharacter(0xFFFE) after the backslash, got {err:?}"
    );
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
// Adjacent string literal concatenation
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
// Adjacent string literals WITHOUT whitespace: OTP scan error
// OTP erl_scan.erl:1502-1505 (scan_string_concat/6): rejects `"abc""def"`.
// ---------------------------------------------------------------------------

#[test]
fn adjacent_string_literals_no_whitespace_rejected() {
    use erly_etf::consult::ParseErrorKind;
    let err = parse_term(b"\"abc\"\"def\".").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::AdjacentStringLiterals),
        "expected AdjacentStringLiterals, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// \x{...} UNICODE filter: OTP rejects 0xFFFE, 0xFFFF, surrogates
// OTP erl_scan.erl:464-468 (?UNICODE macro), erl_scan.erl:1782-1786
// (scan_hex_end).
// ---------------------------------------------------------------------------

#[test]
fn hex_escape_fffe_rejected() {
    use erly_etf::consult::ParseErrorKind;
    let err = parse_term(b"\"\\x{FFFE}\".").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadStringEscape { .. }),
        "expected BadStringEscape for \\x{{FFFE}}, got {err:?}"
    );
}

#[test]
fn hex_escape_ffff_rejected() {
    use erly_etf::consult::ParseErrorKind;
    let err = parse_term(b"\"\\x{FFFF}\".").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadStringEscape { .. }),
        "expected BadStringEscape for \\x{{FFFF}}, got {err:?}"
    );
}

#[test]
fn hex_escape_surrogate_d800_rejected() {
    use erly_etf::consult::ParseErrorKind;
    let err = parse_term(b"\"\\x{D800}\".").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadStringEscape { .. }),
        "expected BadStringEscape for surrogate \\x{{D800}}, got {err:?}"
    );
}

#[test]
fn hex_escape_surrogate_dfff_rejected() {
    use erly_etf::consult::ParseErrorKind;
    let err = parse_term(b"\"\\x{DFFF}\".").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadStringEscape { .. }),
        "expected BadStringEscape for surrogate \\x{{DFFF}}, got {err:?}"
    );
}

#[test]
fn hex_escape_above_10ffff_rejected() {
    use erly_etf::consult::ParseErrorKind;
    let err = parse_term(b"\"\\x{110000}\".").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadStringEscape { .. }),
        "expected BadStringEscape for \\x{{110000}}, got {err:?}"
    );
}

#[test]
fn hex_escape_10ffff_accepted() {
    // 0x10FFFF is the last valid Unicode scalar value.
    assert_eq!(
        parse_term(b"\"\\x{10FFFF}\".").unwrap(),
        list_of_codepoints(&[0x10FFFF])
    );
}

#[test]
fn hex_escape_dfff_plus_one_accepted() {
    // 0xE000 is the first code point after the surrogate range.
    assert_eq!(
        parse_term(b"\"\\x{E000}\".").unwrap(),
        list_of_codepoints(&[0xE000])
    );
}

// ---------------------------------------------------------------------------
// Raw ?UNICODE check: OTP rejects 0xFFFE and 0xFFFF even as raw characters
// (not escapes). OTP erl_scan.erl:464-468 (?UNICODE macro).
// U+FFFE = UTF-8 EF BF BE; U+FFFF = UTF-8 EF BF BF.
// ---------------------------------------------------------------------------

#[test]
fn raw_fffe_in_string_rejected() {
    use erly_etf::consult::ParseErrorKind;
    // Build: "  <U+FFFE>  ".  (the double-quote characters are ASCII)
    let mut input = Vec::new();
    input.push(b'"');
    input.extend_from_slice(&[0xEF, 0xBF, 0xBE]); // U+FFFE in UTF-8
    input.push(b'"');
    input.push(b'.');
    let err = parse_term(&input).unwrap_err();
    assert!(
        matches!(
            err.kind,
            ParseErrorKind::IllegalCharacter { codepoint: 0xFFFE }
        ),
        "expected IllegalCharacter(0xFFFE) for raw U+FFFE in string, got {err:?}"
    );
    assert_eq!(
        err.kind.to_string(),
        "illegal character: codepoint U+FFFE is not valid in Erlang source text"
    );
}

#[test]
fn raw_ffff_in_string_rejected() {
    use erly_etf::consult::ParseErrorKind;
    let mut input = Vec::new();
    input.push(b'"');
    input.extend_from_slice(&[0xEF, 0xBF, 0xBF]); // U+FFFF in UTF-8
    input.push(b'"');
    input.push(b'.');
    let err = parse_term(&input).unwrap_err();
    assert!(
        matches!(
            err.kind,
            ParseErrorKind::IllegalCharacter { codepoint: 0xFFFF }
        ),
        "expected IllegalCharacter(0xFFFF) for raw U+FFFF in string, got {err:?}"
    );
}

#[test]
fn raw_fffe_in_char_literal_rejected() {
    use erly_etf::consult::ParseErrorKind;
    let mut input = Vec::new();
    input.push(b'$');
    input.extend_from_slice(&[0xEF, 0xBF, 0xBE]); // U+FFFE in UTF-8
    input.push(b'.');
    let err = parse_term(&input).unwrap_err();
    assert!(
        matches!(
            err.kind,
            ParseErrorKind::IllegalCharacter { codepoint: 0xFFFE }
        ),
        "expected IllegalCharacter(0xFFFE) for raw U+FFFE in char literal, got {err:?}"
    );
}

#[test]
fn raw_ffff_in_char_literal_rejected() {
    use erly_etf::consult::ParseErrorKind;
    let mut input = Vec::new();
    input.push(b'$');
    input.extend_from_slice(&[0xEF, 0xBF, 0xBF]); // U+FFFF in UTF-8
    input.push(b'.');
    let err = parse_term(&input).unwrap_err();
    assert!(
        matches!(
            err.kind,
            ParseErrorKind::IllegalCharacter { codepoint: 0xFFFF }
        ),
        "expected IllegalCharacter(0xFFFF) for raw U+FFFF in char literal, got {err:?}"
    );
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

#[test]
fn latin1_source_requires_an_encoding_comment() {
    let latin1 = b"%% -*- coding: Latin-1 -*-\n{caf\xe9, \"\xc3\xa9\"}.";
    let utf8 = "{caf\u{e9}, \"\u{c3}\u{a9}\"}.";
    assert_eq!(
        parse_term(latin1).unwrap(),
        parse_term(utf8.as_bytes()).unwrap()
    );
    assert!(erly_etf::consult::probe(latin1));
    assert!(parse_term(b"{'caf\xe9'}.").is_err());
    assert!(parse_term(b"\n\n% coding: latin-1\n{'caf\xe9'}.").is_err());
}

#[test]
fn source_binary_encoding_scan_extends_past_file_limit() {
    use erly_etf::consult::{parse_terms, parse_terms_from_binary, probe};

    let mut source = vec![b'%'];
    source.extend([b' '; 512]);
    source.extend(b"coding: latin-1\n'caf\xe9'.");
    assert!(parse_term(&source).is_err());
    assert!(parse_terms(&source).is_err());
    assert!(!probe(&source));
    assert_eq!(
        parse_terms_from_binary(&source).unwrap(),
        parse_terms("'caf\u{e9}'.".as_bytes()).unwrap()
    );
}
