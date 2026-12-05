//! Unit tests: one constructed input per ParseErrorKind variant.
//!
//! Goal: every variant in `ParseErrorKind` must be reachable via at least
//! one failing parse. This ensures the diagnostic surface is complete.
//! Most variants are constructed here; `UnterminatedBinary` and
//! `BinarySegmentTooLarge` are pinned with their feature fixtures in
//! `consult_unit_binaries.rs`, and `AdjacentStringLiterals` in
//! `consult_unit_strings_chars.rs`.
//!
//! This file is also the stated home of the shapes the differential
//! oracle's `[[reject]]` corpus deliberately excludes -- the ones where
//! erly and OTP both refuse the source but disagree about which position
//! to blame, so the oracle's position assertion cannot cover them. See
//! "The oracle's excluded shapes" below.

use erly_etf::consult::{ParseErrorKind, parse_term, parse_terms};

// ---------------------------------------------------------------------------
// EmptyInput
// ---------------------------------------------------------------------------

#[test]
fn error_empty_input() {
    let err = parse_term(b"").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::EmptyInput),
        "expected EmptyInput, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// UnexpectedEndOfInput
// ---------------------------------------------------------------------------

#[test]
fn error_unexpected_end_of_input_tuple() {
    // Truncated tuple: `{ok` with no closing `}` and no terminating
    // period, so the token stream ends after the element.
    let err = parse_term(b"{ok").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedEndOfInput { .. }),
        "expected UnexpectedEndOfInput, got {err:?}"
    );
}

#[test]
fn error_unexpected_end_of_input_list() {
    let err = parse_term(b"[1, 2").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedEndOfInput { .. }),
        "expected UnexpectedEndOfInput, got {err:?}"
    );
}

/// End-of-input mid-term reports where the input ran out, not the top of
/// the file.
///
/// The oracle's rejection corpus cannot reach this: its probe protocol
/// appends the terminating `.` on both sides, so the token stream always
/// has one more token and the failure surfaces as `UnexpectedToken` rather
/// than `UnexpectedEndOfInput`. Truly truncated input -- a `sys.config` cut
/// off by a failed write, a hand-edited `.appup` -- is only reachable from
/// Rust, so the position is pinned here.
#[test]
fn end_of_input_position_points_at_the_truncation() {
    // Single line: the last token is the comma at column 3.
    let err = parse_term(b"{a,").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedEndOfInput { .. }),
        "expected UnexpectedEndOfInput, got {err:?}"
    );
    assert_eq!(
        (err.line, err.col),
        (1, 3),
        "expected the comma's position, got {err:?}"
    );

    // Multi-line: the whole point of the assertion. A hardcoded position
    // would report line 1 here and send the reader to the top of the file.
    let source = "{\n  first,\n  second,\n";
    let err = parse_term(source.as_bytes()).unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedEndOfInput { .. }),
        "expected UnexpectedEndOfInput, got {err:?}"
    );
    assert_eq!(
        (err.line, err.col),
        (3, 9),
        "expected the last comma on line 3, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// UnexpectedToken
// ---------------------------------------------------------------------------

#[test]
fn error_unexpected_token_in_tuple() {
    // Tuple element followed by wrong delimiter
    let err = parse_term(b"{ok | bad}.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken, got {err:?}"
    );
}

#[test]
fn punctuation_errors_blame_the_offending_character() {
    // `<` not followed by `<`, `=` not followed by `>`, and an unknown
    // punctuation byte each blame their own position, not the character
    // after them -- the convention the variable branch documents and OTP
    // uses (first_location of the offending token).
    let err = parse_term(b"<1.").unwrap_err();
    assert!(
        matches!(
            err.kind,
            ParseErrorKind::UnexpectedToken { expected: "<<", .. }
        ),
        "expected the `<<` UnexpectedToken, got {err:?}"
    );
    assert_eq!((err.line, err.col), (1, 1), "got {err:?}");

    let err = parse_term(b"=2.").unwrap_err();
    assert!(
        matches!(
            err.kind,
            ParseErrorKind::UnexpectedToken { expected: "=>", .. }
        ),
        "expected the `=>` UnexpectedToken, got {err:?}"
    );
    assert_eq!((err.line, err.col), (1, 1), "got {err:?}");

    let err = parse_term(b"&1.").unwrap_err();
    assert!(
        matches!(
            err.kind,
            ParseErrorKind::UnexpectedToken {
                expected: "term",
                ..
            }
        ),
        "expected the term UnexpectedToken, got {err:?}"
    );
    assert_eq!((err.line, err.col), (1, 1), "got {err:?}");
}

// ---------------------------------------------------------------------------
// Dot termination (OTP scan_dot, erl_scan.erl:863-887)
// ---------------------------------------------------------------------------

#[test]
fn dot_before_non_whitespace_is_a_parse_error_everywhere() {
    // A period followed by any character outside `?WHITE_SPACE`, `%`, or
    // end-of-input scans as `erl_scan`'s un-grammatical `.` punctuation
    // token (erl_scan.erl:885-887), which `erl_parse` rejects in every
    // position: `a.b.` is one parse error like OTP's "syntax error
    // before: '.'", not a two-term consult file -- and `{.,ok}.` is
    // rejected like OTP too (probed on OTP 29.1.2).
    let err = parse_term(b"a.b.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken, got {err:?}"
    );
    assert!(
        parse_terms(b"a.b.").is_err(),
        "a.b. must not consult as two terms"
    );
    let err = parse_term(b"{.,ok}.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken for {{.,ok}}., got {err:?}"
    );

    // A dot before whitespace or end of input still terminates.
    use erly_etf::{Atom, Term};
    let a = Term::Atom(Atom::from_utf8(b"a").unwrap());
    assert_eq!(parse_term(b"a.").unwrap(), a);
    assert_eq!(
        parse_terms(b"a. b.").unwrap(),
        vec![a.clone(), Term::Atom(Atom::from_utf8(b"b").unwrap())]
    );
}

#[test]
fn otp_whitespace_ranges_terminate_dots_and_separate_tokens() {
    // `?WHITE_SPACE` (erl_scan.erl:450-452) is ASCII 0..=32 plus the
    // Latin-1 range 0x80..=0xA0 (probed on OTP 29.1.2): the range
    // terminates a dot and separates tokens inside a term. Adjacent
    // atoms separated only by whitespace are still a parse error, like
    // OTP.
    use erly_etf::{Atom, Term};
    let nbsp = "\u{00A0}";
    let source = format!("a.{nbsp}b.");
    let terms = parse_terms(source.as_bytes()).unwrap();
    assert_eq!(
        terms,
        vec![
            Term::Atom(Atom::from_utf8(b"a").unwrap()),
            Term::Atom(Atom::from_utf8(b"b").unwrap())
        ]
    );

    // Whitespace from the top of the range separates tokens inside a term.
    let source = format!("{{a,{nbsp}{nbsp}b}}.");
    let terms = parse_terms(source.as_bytes()).unwrap();
    assert_eq!(
        terms,
        vec![Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"a").unwrap()),
            Term::Atom(Atom::from_utf8(b"b").unwrap())
        ])]
    );

    // Adjacent atoms separated only by the range stay a parse error.
    let source = format!("a{nbsp}b.");
    assert!(parse_terms(source.as_bytes()).is_err());
}

// ---------------------------------------------------------------------------
// InvalidUtf8 position
// ---------------------------------------------------------------------------

#[test]
fn invalid_utf8_error_points_at_the_offending_line() {
    // The valid prefix decides the reported line and column; the
    // offending byte here is the first byte of line 2.
    let err = parse_term(&[b'a', b'\n', 0xFF]).unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::InvalidUtf8 { .. }),
        "expected InvalidUtf8, got {err:?}"
    );
    assert_eq!((err.line, err.col), (2, 1), "got {err:?}");
}

// ---------------------------------------------------------------------------
// UnterminatedString
// ---------------------------------------------------------------------------

#[test]
fn error_unterminated_string() {
    let err = parse_term(b"\"hello.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnterminatedString),
        "expected UnterminatedString, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// UnterminatedAtom
// ---------------------------------------------------------------------------

#[test]
fn error_unterminated_atom() {
    let err = parse_term(b"'hello.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnterminatedAtom),
        "expected UnterminatedAtom, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// BadBinarySegment
//
// A binary whose term terminator arrives while the segment loop still
// wants a value. `UnterminatedBinary` (end of input inside `<<...>>`) is
// pinned exactly in `consult_unit_binaries.rs::unterminated_binary`.
// ---------------------------------------------------------------------------

#[test]
fn error_bad_binary_segment_stray_term_terminator() {
    // `<<1,2,3.` -- the `.` terminates the outer term while still inside the
    // binary, so the segment loop sees a `Dot` where it expects an element or
    // `>>`. The parser surfaces this as `BadBinarySegment`; pin that exact
    // variant so a regression in the error type fails the test.
    let err = parse_term(b"<<1,2,3.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment, got {err:?}"
    );
}

#[test]
fn unexpected_token_diagnostics_stay_small_for_large_literals() {
    // The `found` field names the kind of the unexpected token; it must
    // not copy the token's value, or a megabyte string literal would
    // produce a megabyte diagnostic.
    let src = format!("{{ok \"{}\"}}.", "a".repeat(1 << 20));
    let err = parse_term(src.as_bytes()).unwrap_err();
    let ParseErrorKind::UnexpectedToken { found, .. } = &err.kind else {
        panic!("expected UnexpectedToken, got {err:?}");
    };
    assert!(found.len() < 64, "found was {} bytes: {found}", found.len());
}

// ---------------------------------------------------------------------------
// BadAtomEscape
// ---------------------------------------------------------------------------

#[test]
fn error_bad_atom_escape_invalid_caret_char() {
    // Caret-escape with an out-of-range control character, mirroring the
    // string and char variants below.
    let err = parse_term(b"'\\^!.'").unwrap_err();
    // `!` is not in the valid control-char range (`@..=_` or `a..=z`).
    assert!(
        matches!(err.kind, ParseErrorKind::BadAtomEscape { .. }),
        "expected BadAtomEscape, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// BadStringEscape
// ---------------------------------------------------------------------------

#[test]
fn error_bad_string_escape_invalid_caret_char() {
    // Caret-escape with an out-of-range control character.
    let err = parse_term(b"\"\\^!\".").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadStringEscape { .. }),
        "expected BadStringEscape, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// BadCharEscape
// ---------------------------------------------------------------------------

#[test]
fn error_bad_char_escape_invalid_caret_char() {
    // Char literal with caret-escape pointing at an out-of-range control char.
    let err = parse_term(b"$\\^!.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadCharEscape { .. }),
        "expected BadCharEscape, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// BadInteger
// ---------------------------------------------------------------------------

#[test]
fn error_bad_integer_base() {
    // 37# is an invalid base (max is 36)
    let err = parse_term(b"37#z.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadInteger { .. }),
        "expected BadInteger, got {err:?}"
    );
}

#[test]
fn error_bad_integer_base_digits() {
    // 2#z -- 'z' is not valid in base 2
    let err = parse_term(b"2#z.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadInteger { .. }),
        "expected BadInteger, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// BadFloat
// ---------------------------------------------------------------------------

#[test]
fn error_bad_float_missing_exponent_digits() {
    // `1.5e` with no exponent digits following the `e` -- the number lexer
    // sees an exponent marker with no digits and fails in `lex_number_raw`.
    // Pin the exact `BadFloat` variant so a regression in the error type
    // fails the test.
    let err = parse_term(b"1.5e.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadFloat { .. }),
        "expected BadFloat, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// UnsupportedSyntax: variables
// ---------------------------------------------------------------------------

#[test]
fn error_unsupported_variable() {
    let err = parse_term(b"X.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnsupportedSyntax { .. }),
        "expected UnsupportedSyntax, got {err:?}"
    );
}

#[test]
fn error_unsupported_underscore_variable() {
    let err = parse_term(b"_.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnsupportedSyntax { .. }),
        "expected UnsupportedSyntax, got {err:?}"
    );
}

/// The variable error blames the variable's first character, not the one
/// past its last.
///
/// The tokenizer used to build this error after consuming the whole
/// identifier, so the reported column grew with the name's length: `Foo.`
/// blamed column 4 and `  Foo.` blamed column 6. Every other error site in
/// the parser blames the offending token's own start, and OTP agrees --
/// `erl_parse:parse_term/1` answers `bad term` at `first_location(Expr)`.
/// The single-token case is asserted against OTP by the oracle's rejection
/// corpus; this test covers the lengths and offsets the corpus does not
/// carry.
#[test]
fn variable_error_points_at_the_variable() {
    for (source, expected) in [
        (&b"A."[..], (1, 1)),
        (&b"Foo."[..], (1, 1)),
        (&b"_."[..], (1, 1)),
        (&b"  Foo."[..], (1, 3)),
        (&b"{a, Bar}."[..], (1, 5)),
        (&b"[\n  1,\n  Baz\n]."[..], (3, 3)),
    ] {
        let err = parse_term(source).unwrap_err();
        assert!(
            matches!(err.kind, ParseErrorKind::UnsupportedSyntax { .. }),
            "expected UnsupportedSyntax for {:?}, got {err:?}",
            String::from_utf8_lossy(source)
        );
        assert_eq!(
            (err.line, err.col),
            expected,
            "wrong position for {:?}",
            String::from_utf8_lossy(source)
        );
    }
}

// ---------------------------------------------------------------------------
// TrailingContent
// ---------------------------------------------------------------------------

#[test]
fn error_trailing_content() {
    let err = parse_term(b"foo. bar.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::TrailingContent),
        "expected TrailingContent, got {err:?}"
    );
}

/// Trailing content reports the extra content's first token, per the
/// `ParseError` position contract, not the top of the file.
#[test]
fn error_trailing_content_positions_at_the_extra_term() {
    let err = parse_term(b"foo. bar.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::TrailingContent),
        "expected TrailingContent, got {err:?}"
    );
    assert_eq!(
        (err.line, err.col),
        (1, 6),
        "expected the `bar` token's position, got {err:?}"
    );

    // Multi-line: the extra term's own line, not line 1.
    let err = parse_term(b"ok.\n{two, terms}.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::TrailingContent),
        "expected TrailingContent, got {err:?}"
    );
    assert_eq!(
        (err.line, err.col),
        (2, 1),
        "expected the opening brace on line 2, got {err:?}"
    );
}

/// A malformed tail is still classified as trailing content at its first
/// token once tokenization succeeded; the tail is not parsed further.
#[test]
fn error_trailing_content_does_not_parse_the_tail() {
    let err = parse_term(b"ok.\n{").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::TrailingContent),
        "expected TrailingContent, got {err:?}"
    );
    assert_eq!(
        (err.line, err.col),
        (2, 1),
        "expected the opening brace on line 2, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// InvalidUtf8
// ---------------------------------------------------------------------------

#[test]
fn error_invalid_utf8() {
    // 0xFF 0xFE is not valid UTF-8
    let err = parse_term(&[0xFF, 0xFE, b'.']).unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::InvalidUtf8 { .. }),
        "expected InvalidUtf8, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// AtomTooLong
// ---------------------------------------------------------------------------

#[test]
fn error_atom_too_long() {
    let long: Vec<u8> = std::iter::once(b'\'')
        .chain(std::iter::repeat_n(b'a', 256))
        .chain(std::iter::once(b'\''))
        .chain(std::iter::once(b'.'))
        .collect();
    let err = parse_term(&long).unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::AtomTooLong { .. }),
        "expected AtomTooLong, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// parse_terms: empty input returns empty vec (not EmptyInput)
// ---------------------------------------------------------------------------

#[test]
fn parse_terms_empty_input_ok() {
    let terms = parse_terms(b"").unwrap();
    assert!(terms.is_empty());
}

#[test]
fn parse_terms_two_terms() {
    let terms = parse_terms(b"foo. bar.").unwrap();
    assert_eq!(terms.len(), 2);
}

#[test]
fn deep_tuple_nesting_is_accepted() {
    // The parser used to cap nesting at 128 levels. OTP's `erl_parse` is a
    // yecc parser whose stack lives on the process heap and imposes no such
    // limit, so the cap rejected input OTP accepts. See `deep_nesting.rs`
    // for the far-past-the-old-cap regression tests.
    let depth = 129;
    let source = format!("{}ok{}.", "{".repeat(depth), "}".repeat(depth));
    parse_term(source.as_bytes()).expect("nesting past the old cap is accepted");
}

// ---------------------------------------------------------------------------
// Comments stripped
// ---------------------------------------------------------------------------

#[test]
fn comment_between_tokens() {
    use erly_symbols::Atom;
    let t = parse_term(b"% this is a comment\nfoo.").unwrap();
    assert_eq!(
        t,
        erly_etf::consult::Term::Atom(Atom::from_utf8(b"foo").unwrap())
    );
}

#[test]
fn comment_after_value() {
    use erly_symbols::Atom;
    let t = parse_term(b"foo % end of line comment\n.").unwrap();
    assert_eq!(
        t,
        erly_etf::consult::Term::Atom(Atom::from_utf8(b"foo").unwrap())
    );
}

// ---------------------------------------------------------------------------
// Trailing commas
//
// OTP's grammar has no trailing-comma production for any of the four
// bracketed forms: `tuple -> '{' '}' | '{' exprs '}'` with
// `exprs -> expr | expr ',' exprs`, and the same shape for
// `bin_elements`, `list` and `map_expr` (erl_parse.yrl). Every case
// below was checked against `erl_parse:parse_term/1` on OTP 29; the
// accepting ones parse, the rejecting ones answer
// `{error,{1,erl_parse,["syntax error before: ",...]}}`.
//
// A decoder that accepts input OTP rejects is the inverse of this
// project's fail-loud posture, so each shape gets a test rather than a
// shared loop -- a regression should name the form that broke.
// ---------------------------------------------------------------------------

#[test]
fn error_tuple_trailing_comma() {
    let err = parse_term(b"{a,}.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken, got {err:?}"
    );
}

#[test]
fn error_tuple_trailing_comma_multi_element() {
    let err = parse_term(b"{a,b,}.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken, got {err:?}"
    );
}

#[test]
fn error_tuple_trailing_comma_nested() {
    // The inner tuple is parsed by the same frame, so the fault must
    // surface from an arbitrary depth, not only at the top level.
    let err = parse_term(b"{a,{b,}}.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken, got {err:?}"
    );
}

#[test]
fn error_binary_trailing_comma() {
    let err = parse_term(b"<<1,>>.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::BadBinarySegment { .. }),
        "expected BadBinarySegment, got {err:?}"
    );
}

#[test]
fn error_list_trailing_comma() {
    let err = parse_term(b"[1,].").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken, got {err:?}"
    );
}

#[test]
fn error_map_trailing_comma() {
    let err = parse_term(b"#{a=>1,}.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken, got {err:?}"
    );
}

#[test]
fn empty_and_single_element_forms_still_parse() {
    // The guard against the trailing comma must not cost the empty form
    // (`{}` / `<<>>`, which OTP accepts) or the no-comma form.
    for source in [
        &b"{}."[..],
        &b"{a}."[..],
        &b"{a,b}."[..],
        &b"<<>>."[..],
        &b"<<1>>."[..],
        &b"<<1,2>>."[..],
        &b"[]."[..],
        &b"[1]."[..],
        &b"#{}."[..],
        &b"#{a=>1}."[..],
    ] {
        parse_term(source)
            .unwrap_or_else(|e| panic!("{} should parse: {e:?}", String::from_utf8_lossy(source)));
    }
}

// ---------------------------------------------------------------------------
// The oracle's excluded shapes
//
// The oracle's generator kept three classes out of the
// `[[reject]]` corpus, because the oracle test asserts our error *position*
// against OTP's and these are the shapes where the two conventions differ.
// The exclusions are only honest if the shapes are pinned somewhere, so
// they are pinned here -- by error *kind*, without claiming OTP's position
// convention is ours.
//
// Positions below are erly's, recorded so a silent drift shows up; they are
// deliberately not compared against OTP, which reports (checked against
// `erl_parse:parse_term/1` on the pinned OTP 29):
//
//   `1 + 2`      1:1 bad term          (erly 1:3, at the operator)
//   `foo()`      1:1 bad term          (erly 1:4, at the paren)
//   `#{a := 1}`  1:1 bad term          (erly 1:5, at the `:=`)
//   `a,`         1:3 syntax error      (erly 1:2, at the comma)
//
// The first three are `bad term`: `erl_parse` parses the expression fine
// and only refuses it in `normalise/1`, so it reports `first_location(Expr)`
// -- the start of the whole expression -- rather than the offending token
// (`lib/stdlib/src/erl_parse.yrl:1486-1499`, and the map clause at
// :1965-1970 that raises for `map_field_exact`). The fourth is a genuine
// yecc syntax error that stops one token later than ours: OTP consumes the
// comma and blames the trailing `.`.
// ---------------------------------------------------------------------------

#[test]
fn error_arithmetic_expression_is_not_a_term() {
    let err = parse_term(b"1 + 2.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken, got {err:?}"
    );
    assert_eq!((err.line, err.col), (1, 3), "position drifted: {err:?}");
}

#[test]
fn error_function_call_is_not_a_term() {
    let err = parse_term(b"foo().").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken, got {err:?}"
    );
    assert_eq!((err.line, err.col), (1, 4), "position drifted: {err:?}");
}

#[test]
fn error_map_update_arrow_is_not_a_term() {
    // `:=` builds a `map_field_exact`, which `normalise/1` refuses: only
    // `map_field_assoc` (`=>`) is a term literal.
    let err = parse_term(b"#{a := 1}.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnsupportedSyntax { .. }),
        "expected UnsupportedSyntax, got {err:?}"
    );
    assert_eq!((err.line, err.col), (1, 5), "position drifted: {err:?}");
}

#[test]
fn error_trailing_comma_after_a_bare_term() {
    // The counterexample the corpus rule names: both implementations report
    // a syntax error, but OTP consumes the comma first and blames the `.`.
    let err = parse_term(b"a,.").unwrap_err();
    assert!(
        matches!(err.kind, ParseErrorKind::UnexpectedToken { .. }),
        "expected UnexpectedToken, got {err:?}"
    );
    assert_eq!((err.line, err.col), (1, 2), "position drifted: {err:?}");
}
