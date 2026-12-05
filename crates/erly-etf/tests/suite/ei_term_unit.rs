// Unit tests for the ei_format term parser, as documentation of the
// dialect's quirks. The differential oracle (tests/suite/
// ei_term_oracle.rs, driven by tests/fixtures/ei_term_oracle.toml) is
// the authority on term parity against real libei; it compares parsed
// terms structurally rather than byte-for-byte. These tests pin the
// behaviours that make this dialect notably different from standard
// Erlang term syntax, plus every reachable ParseErrorKind.

use erly_etf::ei::ei_term::{ParseErrorKind, Term, parse_term, parse_term_only};
use erly_etf::{BigInt, EtfFloat, Sign};
use erly_symbols::Atom;

fn term(src: &str) -> Term {
    parse_term_only(src.as_bytes()).expect("source parses")
}

fn err(src: &str) -> ParseErrorKind {
    parse_term_only(src.as_bytes())
        .expect_err("source rejected")
        .kind
}

fn atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn small_list(bytes: &[u8]) -> Term {
    Term::List {
        elements: bytes.iter().map(|&b| Term::SmallInteger(b)).collect(),
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// Integers: the three ei encoder bands
// ---------------------------------------------------------------------------

#[test]
fn int_small_band() {
    assert_eq!(term("0"), Term::SmallInteger(0));
    assert_eq!(term("255"), Term::SmallInteger(255));
    assert_eq!(term("42"), Term::SmallInteger(42));
    assert_eq!(term("+42"), Term::SmallInteger(42));
}

#[test]
fn int_integer_band() {
    assert_eq!(term("256"), Term::Integer(256));
    assert_eq!(term("-1"), Term::Integer(-1));
    assert_eq!(term("-42"), Term::Integer(-42));
    // ERL_MAX = 2^27 - 1 is still INTEGER_EXT.
    assert_eq!(term("134217727"), Term::Integer(134_217_727));
    assert_eq!(term("-134217728"), Term::Integer(-134_217_728));
}

#[test]
fn int_smallbig_band() {
    // ERL_MAX + 1 crosses into SMALL_BIG even though it fits i32.
    assert_eq!(
        term("134217728"),
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0x00, 0x00, 0x00, 0x08], // LE 0x08000000
        })
    );
    // i32::MAX exceeds ERL_MAX, so it is a bignum here (not Integer).
    assert_eq!(
        term("2147483647"),
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xFF, 0xFF, 0xFF, 0x7F],
        })
    );
    assert_eq!(
        term("-134217729"),
        Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![0x01, 0x00, 0x00, 0x08],
        })
    );
}

#[test]
fn int_sscanf_saturates_above_i64() {
    // ei's pdigit uses sscanf("%ld"), which saturates at LONG_MAX.
    assert_eq!(
        term("99999999999999999999"),
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F], // i64::MAX
        })
    );
    assert_eq!(term("9223372036854775807"), term("99999999999999999999"));
}

// ---------------------------------------------------------------------------
// Floats: the no-`e`-in-the-scan-loop-but-sscanf-reads-the-exponent quirk
// ---------------------------------------------------------------------------

#[test]
fn float_basic() {
    assert_eq!(term("1.0"), Term::Float(EtfFloat::try_from(1.0).unwrap()));
    assert_eq!(term("-1.5"), Term::Float(EtfFloat::try_from(-1.5).unwrap()));
    // A trailing dot is a valid float (sscanf "%lf" reads "1.").
    assert_eq!(term("1."), Term::Float(EtfFloat::try_from(1.0).unwrap()));
}

#[test]
fn float_exponent_is_read_by_sscanf() {
    // The scan loop stops at `e`, but sscanf("%lf", start) reads the
    // exponent: 1.0e5 -> 100000.0 (NOT 1.0 with e5 dangling).
    assert_eq!(
        term("1.0e5"),
        Term::Float(EtfFloat::try_from(100000.0).unwrap())
    );
    assert_eq!(
        term("2.5e-3"),
        Term::Float(EtfFloat::try_from(0.0025).unwrap())
    );
    assert_eq!(
        term("1.5E2"),
        Term::Float(EtfFloat::try_from(150.0).unwrap())
    );
}

#[test]
fn float_exponent_cursor_stays_at_e() {
    // Because the scan loop stops at `e`, the cursor stays there and
    // the exponent bytes are TRAILING (the value is still 100000.0).
    let p = parse_term(b"1.0e5").unwrap();
    assert_eq!(p.term, Term::Float(EtfFloat::try_from(100000.0).unwrap()));
    assert_eq!(p.consumed, 3); // "1.0"
    assert_eq!(p.trailing, 2); // "e5"
}

#[test]
fn float_followed_by_multibyte_utf8_does_not_panic() {
    // strtod_value must slice on ASCII char boundaries: a multibyte
    // UTF-8 byte right after the number must not split mid-char.
    let p = parse_term("1.0é".as_bytes()).unwrap();
    assert_eq!(p.term, Term::Float(EtfFloat::try_from(1.0).unwrap()));
    assert_eq!(p.consumed, 3); // "1.0"; the é bytes are trailing
}

#[test]
fn float_overflow_is_rejected_not_fabricated() {
    // Rust's f64::from_str returns Ok(inf) on overflow, so the
    // prefix-shortening loop accepts the whole run as infinity and the old
    // `EtfFloat::try_from(value).expect(...)` panicked -- on the public API,
    // on caller-supplied bytes. ei rejects the same literal
    // (ei_encode_double returns -1 for non-finite), so BadFloat is parity.
    assert_eq!(err("1.0e999"), ParseErrorKind::BadFloat);
    assert_eq!(err("-1.0e999"), ParseErrorKind::BadFloat);
    assert_eq!(err("+1.0e999"), ParseErrorKind::BadFloat);
    // Nested inside collections: the element's own kind surfaces, not
    // BadList / BadTuple / BadMap.
    assert_eq!(err("[1.0e999]"), ParseErrorKind::BadFloat);
    assert_eq!(err("{a,1.0e999}"), ParseErrorKind::BadFloat);
    assert_eq!(err("#{a => 1.0e999}"), ParseErrorKind::BadFloat);
}

#[test]
fn float_overflow_offset_names_the_literal() {
    // The offset is the first byte of the literal, matching the crate's
    // other span-anchored errors (AtomTooLong uses the atom's start).
    let e = parse_term_only(b"[7,1.0e999]").expect_err("source rejected");
    assert_eq!(e.kind, ParseErrorKind::BadFloat);
    assert_eq!(e.offset, 3);
}

#[test]
fn float_prefix_matches_longest_parsable_prefix() {
    // strtod_value used to find the float prefix by shortening the candidate
    // one byte at a time until f64::from_str accepted it. It now scans the
    // strtod grammar in one forward pass. Enumerate every string up to five
    // bytes over the alphabet that can appear in a decimal float and assert
    // the two agree on the parsed value -- which pins the grammar, since a
    // shorter or longer prefix gives a different number (or an error).
    const ALPHABET: &[u8] = b"+-.eE01";

    fn longest_parsable(s: &str) -> Option<u64> {
        (0..=s.len())
            .rev()
            .find_map(|end| s[..end].parse::<f64>().ok())
            .map(|v| v.to_bits())
    }

    /// Mirror of `pdigit`'s scan loop: is this input one it hands to
    /// `strtod_value` (rather than to the integer path)? It requires a
    /// `[+-]?<digit>` opener and a `.` in the leading `[0-9.]` run -- the loop
    /// stops at `e` and at a second `.`, so neither is reached through there.
    fn pdigit_takes_float_path(b: &[u8]) -> bool {
        let mut i = 0;
        if matches!(b.first(), Some(b'+' | b'-')) {
            i += 1;
        }
        if !matches!(b.get(i), Some(b'0'..=b'9')) {
            return false;
        }
        let mut dotp = false;
        while let Some(&c) = b.get(i) {
            if c.is_ascii_digit() {
                i += 1;
            } else if !dotp && c == b'.' {
                dotp = true;
                i += 1;
            } else {
                break;
            }
        }
        dotp
    }

    fn parsed_by_scanner(s: &str) -> Option<u64> {
        // Drive the scanner the way pdigit does. It only enters on
        // `[+-]?<digit>`, so feed it through the public API and read back
        // the value; inputs it will not accept are skipped by the caller.
        // A float-path input must come back as `Term::Float`, and the
        // comparison is on raw bits so a sign-of-zero difference cannot
        // hide behind f64 equality.
        match parse_term(s.as_bytes()) {
            Ok(p) => match p.term {
                Term::Float(f) => Some(f64::from(f).to_bits()),
                other => panic!("float-path input {s:?} produced {other:?}"),
            },
            Err(_) => None,
        }
    }

    let mut buf = Vec::new();
    let mut checked = 0usize;
    for len in 1..=5usize {
        let mut idx = vec![0usize; len];
        loop {
            buf.clear();
            buf.extend(idx.iter().map(|&i| ALPHABET[i]));
            let s = core::str::from_utf8(&buf).unwrap();
            if pdigit_takes_float_path(&buf) {
                checked += 1;
                assert_eq!(
                    parsed_by_scanner(s),
                    longest_parsable(s),
                    "float prefix disagreed on {s:?}"
                );
            }
            // Odometer increment.
            let mut k = len;
            while k > 0 {
                k -= 1;
                idx[k] += 1;
                if idx[k] < ALPHABET.len() {
                    break;
                }
                idx[k] = 0;
                if k == 0 {
                    break;
                }
            }
            if idx.iter().all(|&i| i == 0) {
                break;
            }
        }
    }
    assert!(checked > 500, "expected a real corpus, checked {checked}");
}

#[test]
fn float_prefix_scan_is_not_quadratic() {
    // `1.` + N digits + `e` + N `+` : every prefix ending in `+` fails, and
    // the old shorten-one-byte-and-retry loop rescanned the whole mantissa
    // on each of the N attempts. 60 KB of this took 118 ms in release and a
    // 300 KB input took 2.7 s in a debug build; the forward scan is a single
    // pass, milliseconds at any of these sizes.
    //
    // The bound is the workspace default nextest slow-timeout
    // (`.config/nextest.toml`: 60s warning periods, terminated after the
    // third), which applies to every test without a scoped override,
    // including this one. An in-test clock can only be read once the parse
    // has already returned, so it bounds nothing: a quadratic regression
    // runs to completion first and only then fails. The harness bound
    // actually terminates.
    let n = 300_000;
    let src = format!("1.{}e{}", "1".repeat(n), "+".repeat(n));
    let p = parse_term(src.as_bytes()).expect("mantissa parses, exponent is trailing");
    assert!(matches!(p.term, Term::Float(_)));
}

#[test]
fn float_underflow_is_zero_not_an_error() {
    // Underflow is not overflow: f64::from_str returns Ok(0.0), which is
    // finite, and C strtod does the same. No error.
    let p = parse_term(b"1.0e-999").unwrap();
    assert_eq!(p.term, Term::Float(EtfFloat::try_from(0.0).unwrap()));
}

#[test]
fn bare_exponent_int_is_integer_then_trailing() {
    // No `.`, so pdigit takes the integer path: "1e10" -> int 1, then
    // "e10" trailing.
    let p = parse_term(b"1e10").unwrap();
    assert_eq!(p.term, Term::SmallInteger(1));
    assert_eq!(p.consumed, 1);
    assert_eq!(p.trailing, 3);
}

// ---------------------------------------------------------------------------
// Atoms: truncation, latin-1 reading, no escape processing
// ---------------------------------------------------------------------------

#[test]
fn atom_bare() {
    assert_eq!(term("foo"), atom("foo"));
    assert_eq!(term("foo_bar@baz"), atom("foo_bar@baz"));
    assert_eq!(term("fooBAR123"), atom("fooBAR123"));
}

#[test]
fn atom_truncates_at_255_input_bytes() {
    // ei TRUNCATES (does not fail) at MAXATOMLEN-1 = 255.
    let long = "a".repeat(300);
    let t = term(&long);
    match &t {
        Term::Atom(a) => assert_eq!(a.as_str().len(), 255),
        other => panic!("expected truncated atom, got {other:?}"),
    }
}

#[test]
fn atom_quoted() {
    assert_eq!(term("'Hello World'"), atom("Hello World"));
    assert_eq!(term("'node@host'"), atom("node@host"));
}

#[test]
fn atom_quoted_escape_keeps_backslash_literal() {
    // ei does NOT decode escapes: a `\'` keeps the atom going but the
    // backslash stays a literal byte. `'it\'s'` -> the atom `it\` (the
    // closing quote after `s` is the real terminator only because the
    // `'` after `it\` is escaped; ei's pquotedatom checks the byte
    // before the quote). Empirically this yields the 3-byte atom
    // `it\` (verified by the oracle).
    assert_eq!(term(r"'it\'s'"), atom(r"it\"));
}

#[test]
fn atom_quoted_latin1_multibyte() {
    // ei reads the source bytes as latin-1 and re-encodes to utf-8.
    // The source `café` is utf-8 bytes [c3 a9] for é; ei reads each
    // byte as a latin-1 codepoint (Ã, ©), so the atom is "cafÃ©".
    assert_eq!(term("'café'"), atom("cafÃ©"));
}

// ---------------------------------------------------------------------------
// Strings: charlist shape, byte length, no escape processing
// ---------------------------------------------------------------------------

#[test]
fn string_charlist() {
    assert_eq!(term("\"hello\""), small_list(b"hello"));
}

#[test]
fn string_empty_is_nil() {
    // ei encodes a zero-length string as NIL_EXT (the empty list).
    assert_eq!(term("\"\""), Term::Nil);
}

#[test]
fn string_no_escape_decode() {
    // `\n` stays as the two literal bytes `\` `n`.
    assert_eq!(term("\"a\\nb\""), small_list(b"a\\nb"));
}

#[test]
fn tilde_inside_string_is_literal_text() {
    // A `~` in a term position is the directive path and is rejected,
    // but inside `"..."` it is an ordinary byte (ei's pstring copies
    // string bytes verbatim).
    assert_eq!(
        term("[\"~\"]"),
        Term::List {
            elements: vec![small_list(b"~")],
            tail: Box::new(Term::Nil),
        }
    );
}

#[test]
fn string_byte_length_not_codepoints() {
    // Multibyte utf-8 counts as bytes: "héllo" is 6 bytes.
    assert_eq!(term("\"héllo\""), small_list("héllo".as_bytes()));
}

// ---------------------------------------------------------------------------
// Lists, tuples, maps
// ---------------------------------------------------------------------------

#[test]
fn list_proper() {
    assert_eq!(term("[]"), Term::Nil);
    assert_eq!(
        term("[1,2,3]"),
        Term::List {
            elements: vec![
                Term::SmallInteger(1),
                Term::SmallInteger(2),
                Term::SmallInteger(3)
            ],
            tail: Box::new(Term::Nil),
        }
    );
    assert_eq!(
        term("[[]]"),
        Term::List {
            elements: vec![Term::Nil],
            tail: Box::new(Term::Nil),
        }
    );
}

#[test]
fn list_spaced_bar_folds_to_proper() {
    // The whitespace-sensitive quirk: a space before `|` is consumed as
    // plist's `after`, defeating the improper-tail detection. `[1 | 2]`
    // therefore parses as the PROPER list `[1, 2]`, not improper.
    assert_eq!(
        term("[1 | 2]"),
        Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        }
    );
    assert_eq!(
        term("[1, 2 | 3]"),
        Term::List {
            elements: vec![
                Term::SmallInteger(1),
                Term::SmallInteger(2),
                Term::SmallInteger(3)
            ],
            tail: Box::new(Term::Nil),
        }
    );
}

#[test]
fn list_eager_bar_is_improper_cons() {
    // `[1|2]` (no space before `|`) is the eager-improper form. ei
    // emits degenerate headerless bytes (int(1) ++ int(2)); the
    // semantically-correct Term is the improper cons `[1 | 2]`. The
    // parser produces that correct value; the oracle excludes these
    // (ei's bytes are not a single decodable term). See the scope doc.
    assert_eq!(
        term("[1|2]"),
        Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::SmallInteger(2)),
        }
    );
    assert_eq!(
        term("[1,2|3]"),
        Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::SmallInteger(3)),
        }
    );
    assert_eq!(
        term("[a|b]"),
        Term::List {
            elements: vec![atom("a")],
            tail: Box::new(atom("b")),
        }
    );
}

#[test]
fn list_empty_eager_bar_collapses_to_nil() {
    // ei accepts `[||]` / `[,|]` and emits an EMPTY ei_x_buff (zero
    // bytes); no single ETF term encodes to zero bytes, so the parser
    // collapses these degenerate forms to Nil. (Regression: these used
    // to panic via an over-tight `expect`.)
    assert_eq!(term("[||]"), Term::Nil);
    assert_eq!(term("[,|]"), Term::Nil);
}

#[test]
fn quoted_atom_too_long_is_rejected() {
    // Quoted atoms REJECT at >= MAXATOMLEN (256) bytes, unlike bare
    // atoms which truncate at 255. (Regression: used to panic in
    // Atom::from_latin1.)
    let long = format!("'{}'", "a".repeat(300));
    assert_eq!(err(&long), ParseErrorKind::AtomTooLong);
    // 256 chars is exactly MAXATOMLEN -> rejected.
    let at_limit = format!("'{}'", "a".repeat(256));
    assert_eq!(err(&at_limit), ParseErrorKind::AtomTooLong);
    // 255 chars is the largest accepted quoted atom.
    let ok = format!("'{}'", "a".repeat(255));
    match &term(&ok) {
        Term::Atom(a) => assert_eq!(a.as_str().len(), 255),
        other => panic!("expected 255-char atom, got {other:?}"),
    }
}

#[test]
fn tuple() {
    assert_eq!(term("{}"), Term::Tuple(vec![]));
    assert_eq!(
        term("{1,2}"),
        Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)])
    );
    assert_eq!(
        term("{a,{b,c}}"),
        Term::Tuple(vec![atom("a"), Term::Tuple(vec![atom("b"), atom("c")])])
    );
}

#[test]
fn wide_flat_lists_and_tuples_fit_on_a_small_stack() {
    const ELEMENTS: usize = 10_000;

    let body = std::iter::repeat_n("1", ELEMENTS)
        .collect::<Vec<_>>()
        .join(",");
    let list = format!("[{body}]");
    let tuple = format!("{{{body}}}");

    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || {
            assert!(matches!(
                term(&list),
                Term::List { ref elements, .. } if elements.len() == ELEMENTS
            ));
            assert!(matches!(
                term(&tuple),
                Term::Tuple(ref elements) if elements.len() == ELEMENTS
            ));
        })
        .expect("spawn small-stack parser")
        .join()
        .expect("small-stack parser completes");
}

#[test]
fn map() {
    assert_eq!(term("#{}"), Term::Map(vec![]));
    assert_eq!(
        term("#{a => 1}"),
        Term::Map(vec![(atom("a"), Term::SmallInteger(1))])
    );
    assert_eq!(
        term("#{a => 1, b => 2}"),
        Term::Map(vec![
            (atom("a"), Term::SmallInteger(1)),
            (atom("b"), Term::SmallInteger(2)),
        ])
    );
}

// ---------------------------------------------------------------------------
// Trailing bytes: ei parses one term and ignores the rest
// ---------------------------------------------------------------------------

#[test]
fn trailing_bytes_after_first_term() {
    let p = parse_term(b"[1,2]garbage").unwrap();
    assert_eq!(
        p.term,
        Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        }
    );
    assert_eq!(p.consumed, 5); // "[1,2]"
    assert_eq!(p.trailing, 7); // "garbage"
}

#[test]
fn trailing_second_token_ignored() {
    let p = parse_term(b"42 43").unwrap();
    assert_eq!(p.term, Term::SmallInteger(42));
    assert_eq!(p.trailing, 3); // " 43"
}

#[test]
fn leading_whitespace_skipped() {
    let p = parse_term(b"  [1,2]  ").unwrap();
    assert_eq!(
        p.term,
        Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        }
    );
    // consumed counts leading skipped whitespace + the term; the two
    // trailing spaces are unconsumed.
    assert_eq!(p.trailing, 2);
}

// ---------------------------------------------------------------------------
// ParseErrorKind: every variant reachable
// ---------------------------------------------------------------------------

#[test]
fn err_empty() {
    assert_eq!(err(""), ParseErrorKind::Empty);
    assert_eq!(err("   "), ParseErrorKind::Empty);
}

#[test]
fn err_unexpected_byte() {
    // Binaries are rejected (no << case).
    assert_eq!(err("<<1,2,3>>"), ParseErrorKind::UnexpectedByte);
    // Uppercase atom start (a variable).
    assert_eq!(err("Var"), ParseErrorKind::UnexpectedByte);
    // Underscore start (a variable).
    assert_eq!(err("_X"), ParseErrorKind::UnexpectedByte);
    // The `~` vararg format path is unusable; rejected.
    assert_eq!(err("~a"), ParseErrorKind::UnexpectedByte);
    // A bare leading dot.
    assert_eq!(err(".5"), ParseErrorKind::UnexpectedByte);
    // `$a` char literal is not the ei dialect.
    assert_eq!(err("$a"), ParseErrorKind::UnexpectedByte);
}

#[test]
fn err_unterminated_string() {
    assert_eq!(err("\"unclosed"), ParseErrorKind::UnterminatedString);
    // An embedded NUL terminator names the NUL's own byte, not the end
    // of the whole input.
    let e = parse_term_only(b"\"a\0rest\"").expect_err("rejected");
    assert_eq!(e.offset, 2);
}

#[test]
fn err_unterminated_quoted_atom() {
    assert_eq!(err("'unclosed"), ParseErrorKind::UnterminatedQuotedAtom);
    let e = parse_term_only(b"'a\0rest'").expect_err("rejected");
    assert_eq!(e.offset, 2);
}

#[test]
fn err_bad_list() {
    assert_eq!(err("[1,]"), ParseErrorKind::BadList);
    assert_eq!(err("[1|2,3]"), ParseErrorKind::BadList);
    // The lookahead sits on the offending byte itself.
    let e = parse_term_only(b"[1|2,3]").expect_err("rejected");
    assert_eq!(e.offset, 4);
}

#[test]
fn err_bad_tuple() {
    assert_eq!(err("{1,}"), ParseErrorKind::BadTuple);
    assert_eq!(err("{,}"), ParseErrorKind::BadTuple);
}

#[test]
fn err_bad_map() {
    // BadMap is the map's own structural failure: a missing `=>` or a
    // missing pair separator.
    assert_eq!(err("#{a 1}"), ParseErrorKind::BadMap);
    assert_eq!(err("#{a => 1 b => 2}"), ParseErrorKind::BadMap);
    // The `=>` lookahead names the byte where `=>` was expected.
    let e = parse_term_only(b"#{a 1}").expect_err("rejected");
    assert_eq!(e.offset, 4);
}

#[test]
fn err_bad_map_element_propagates_inner_kind() {
    // A malformed map *value* / *key* surfaces the inner element's
    // error kind (more precise than a blanket BadMap): `#{a => }` fails
    // parsing the value `}` as a term; `#{a => 1,}` fails parsing the
    // next key `}`.
    assert_eq!(err("#{a => }"), ParseErrorKind::UnexpectedByte);
    assert_eq!(err("#{a => 1,}"), ParseErrorKind::UnexpectedByte);
}

#[test]
fn err_carries_offset() {
    let e = parse_term_only(b"<<1>>").expect_err("rejected");
    assert_eq!(e.offset, 0);
}

// ---------------------------------------------------------------------------
// Nesting depth: bounded by memory, not by the Rust call stack
// ---------------------------------------------------------------------------

#[test]
fn deep_unterminated_nesting_is_a_typed_error() {
    // The scan functions used to be mutually recursive, so 40 000 bytes of
    // `{` drove one recursion per byte and overflowed the stack in a
    // release build -- an abort, not a panic, so no caller could catch it.
    // Partially-built collections live on a heap frame stack now, and
    // unterminated input surfaces the ordinary end-of-input error. Drive
    // all three openers: `[`, `{`, and `#{` are separate frame paths.
    for open in ["[", "{", "#{"] {
        let src = open.repeat(40_000);
        assert_eq!(err(&src), ParseErrorKind::Empty, "{open} repeated");
    }

    // Depth is bounded by memory rather than by a constant, so more than
    // an order of magnitude deeper behaves the same way.
    assert_eq!(err(&"{".repeat(1_000_000)), ParseErrorKind::Empty);
}

#[test]
fn deeply_nested_terms_fit_on_a_small_stack() {
    // The sibling of `wide_flat_lists_and_tuples_fit_on_a_small_stack`:
    // real nesting, thousands of levels past what a 128 KiB stack could
    // carry under the old mutually-recursive scanner. Parsing, walking,
    // and dropping the result all avoid the native stack -- `erly-etf`'s
    // `Term` uses heap worklists for `Drop`, `PartialEq`, and `Debug`, and
    // the scanner now matches.
    const DEPTH: usize = 50_000;

    let src = format!("{}{}", "[".repeat(DEPTH), "]".repeat(DEPTH));

    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || {
            let term = parse_term_only(src.as_bytes()).expect("deeply nested list parses");

            // Walk every level; the innermost `[]` is `Nil`.
            let mut cursor = &term;
            let mut levels = 0usize;
            loop {
                match cursor {
                    Term::List { elements, tail } => {
                        assert_eq!(**tail, Term::Nil, "level {levels} tail");
                        assert_eq!(elements.len(), 1, "level {levels} arity");
                        levels += 1;
                        cursor = &elements[0];
                    }
                    Term::Nil => break,
                    other => panic!("level {levels}: expected a list or nil, got {other:?}"),
                }
            }
            assert_eq!(levels, DEPTH - 1);
        })
        .expect("spawn small-stack parser")
        .join()
        .expect("small-stack parser completes");
}
