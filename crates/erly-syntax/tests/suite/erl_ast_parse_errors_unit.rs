// Per-ParseError-variant unit tests for variants not yet directly exercised
// in any other test file.
//
// Covered here (variants with no prior direct test):
//   - ExpectedInteger
//   - ExpectedList
//   - ExpectedString
//   - UnknownFormTag (top-level form with unrecognised tag)
//   - BadAtomInForm (Display + Error::source coverage; triggering via parsing
//     requires a term whose tag atom string exceeds 255 chars, which the Atom
//     type rejects at construction -- so we verify the Display impl directly)
//   - NestingTooDeep
//
// Variants already directly tested elsewhere are *not* duplicated:
//   ExpectedTuple       -- parse_forms_unit / parse_complex_forms_unit
//   ExpectedAtom        -- parse_forms_unit
//   WrongArity          -- parse_forms_unit / parse_expr_unit / parse_type_unit
//   UnknownExpressionTag -- parse_expr_unit
//   UnknownTypeTag      -- parse_type_unit
//   BadAnnotation       -- parse_forms_unit
//   BadIntegerWidth     -- parse_forms_unit
//   ModuleAttributeMissing   -- parse_forms_unit
//   DuplicateModuleAttribute -- parse_forms_unit
//   ParseMarkerInDbgi   -- parse_forms_unit

use erly_etf::Term;
use erly_symbols::Atom;
use erly_syntax::erl_ast::{ParseError, TermDescription, parse_form, print_form};

// ---------------------------------------------------------------------------
// Construction helpers
// ---------------------------------------------------------------------------

fn term_atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn small_int(n: u8) -> Term {
    Term::SmallInteger(n)
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

fn list(elems: Vec<Term>) -> Term {
    Term::List {
        elements: elems,
        tail: Box::new(Term::Nil),
    }
}

/// Build `{attribute, Anno, AttrName, Value}`.
fn attribute(anno: Term, attr: &str, value: Term) -> Term {
    tuple(vec![term_atom("attribute"), anno, term_atom(attr), value])
}

// ---------------------------------------------------------------------------
// ExpectedInteger
// ---------------------------------------------------------------------------

#[test]
fn expected_integer_from_export_arity_slot() {
    // {attribute, 1, export, [{f, atom}]} -- arity slot holds an atom, not an integer.
    // parse_fun_ref -> expect_u32_arity -> expect_integer_i64 -> ExpectedInteger.
    let bad_entry = tuple(vec![term_atom("f"), term_atom("not_an_integer")]);
    let bad = attribute(small_int(1), "export", list(vec![bad_entry]));
    match parse_form(bad) {
        Err(ParseError::ExpectedInteger {
            got: TermDescription::Atom(_),
        }) => {}
        other => panic!("expected ExpectedInteger(Atom), got {other:?}"),
    }
}

#[test]
fn expected_integer_from_file_line_slot() {
    // {attribute, 1, file, {"foo.erl", bad_atom}} -- line slot is an atom.
    let path_chars: Vec<Term> = "foo.erl".bytes().map(Term::SmallInteger).collect();
    let bad_value = tuple(vec![list(path_chars), term_atom("not_a_line")]);
    let bad = attribute(small_int(1), "file", bad_value);
    match parse_form(bad) {
        Err(ParseError::ExpectedInteger {
            got: TermDescription::Atom(_),
        }) => {}
        other => panic!("expected ExpectedInteger for file line, got {other:?}"),
    }
}

#[test]
fn expected_integer_display() {
    let e = ParseError::ExpectedInteger {
        got: TermDescription::Atom("foo".to_owned()),
    };
    let msg = e.to_string();
    assert!(
        msg.contains("expected integer"),
        "Display should mention 'expected integer': {msg}"
    );
    assert!(
        msg.contains("atom(foo)"),
        "Display should mention what was got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// ExpectedList
// ---------------------------------------------------------------------------

#[test]
fn expected_list_from_export_value() {
    // {attribute, 1, export, 42} -- value is an integer, not a list.
    let bad = attribute(small_int(1), "export", small_int(42));
    match parse_form(bad) {
        Err(ParseError::ExpectedList {
            got: TermDescription::Integer,
        }) => {}
        other => panic!("expected ExpectedList(Integer) for export, got {other:?}"),
    }
}

#[test]
fn expected_list_from_function_clauses_slot() {
    // {function, 1, foo, 0, not_a_list} -- clauses slot is an atom.
    let bad = tuple(vec![
        term_atom("function"),
        small_int(1),
        term_atom("foo"),
        small_int(0),
        term_atom("not_a_list"),
    ]);
    match parse_form(bad) {
        Err(ParseError::ExpectedList { .. }) => {}
        other => panic!("expected ExpectedList for function clauses, got {other:?}"),
    }
}

#[test]
fn expected_list_improper_in_export() {
    // {attribute, 1, export, [f/0 | improper_tail]} -- improper list.
    let entry = tuple(vec![term_atom("f"), small_int(0)]);
    let improper = Term::List {
        elements: vec![entry],
        tail: Box::new(term_atom("bad_tail")),
    };
    let bad = attribute(small_int(1), "export", improper);
    match parse_form(bad) {
        Err(ParseError::ExpectedList { .. }) => {}
        other => panic!("expected ExpectedList for improper export list, got {other:?}"),
    }
}

#[test]
fn expected_list_display() {
    let e = ParseError::ExpectedList {
        got: TermDescription::Integer,
    };
    let msg = e.to_string();
    assert!(
        msg.contains("expected list"),
        "Display should mention 'expected list': {msg}"
    );
}

// ---------------------------------------------------------------------------
// ExpectedString
// ---------------------------------------------------------------------------

#[test]
fn expected_string_from_file_path_slot() {
    // {attribute, 1, file, {42, 1}} -- path slot is an integer, not a char-list or binary.
    let bad_value = tuple(vec![small_int(42), small_int(1)]);
    let bad = attribute(small_int(1), "file", bad_value);
    match parse_form(bad) {
        Err(ParseError::ExpectedString {
            got: TermDescription::Integer,
        }) => {}
        other => panic!("expected ExpectedString(Integer) for file path, got {other:?}"),
    }
}

#[test]
fn expected_string_display() {
    let e = ParseError::ExpectedString {
        got: TermDescription::Tuple { arity: 3 },
    };
    let msg = e.to_string();
    assert!(
        msg.contains("expected string"),
        "Display should mention 'expected string': {msg}"
    );
    assert!(
        msg.contains("tuple(3)"),
        "Display should describe what was got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// UnknownFormTag (top-level form with unrecognised tag, reached via parse_form)
// ---------------------------------------------------------------------------

#[test]
fn unknown_form_tag_via_parse_form() {
    // {walrus_operator, 1, foo} -- not a known top-level form tag.
    let bad = tuple(vec![
        term_atom("walrus_operator"),
        small_int(1),
        term_atom("foo"),
    ]);
    match parse_form(bad) {
        Err(ParseError::UnknownFormTag { tag }) => {
            assert_eq!(tag.as_str(), "walrus_operator");
        }
        other => panic!("expected UnknownFormTag, got {other:?}"),
    }
}

#[test]
fn unknown_form_tag_display() {
    let e = ParseError::UnknownFormTag {
        tag: Atom::known("quux"),
    };
    let msg = e.to_string();
    assert!(
        msg.contains("unknown form tag") && msg.contains("quux"),
        "Display should mention tag name: {msg}"
    );
}

// ---------------------------------------------------------------------------
// BadAtomInForm -- Display and Error::source only.
//
// Triggering this via parse_form would require putting a >255-char Atom into
// a Term tuple (which Atom::from_utf8 / Atom::from_str rejects at
// construction time, so it cannot appear in a well-formed Term).  The
// variant is kept for hypothetical future callers who construct Terms
// from raw bytes.  We verify the public contract (Display + source()) here.
// ---------------------------------------------------------------------------

#[test]
fn bad_atom_in_form_display_and_source() {
    use erly_symbols::AtomError;
    let e = ParseError::BadAtomInForm {
        source: AtomError::TooLong,
    };
    let msg = e.to_string();
    assert!(
        msg.contains("bad atom"),
        "Display should mention 'bad atom': {msg}"
    );
    // Error::source() must be Some for this variant.
    use std::error::Error;
    assert!(
        e.source().is_some(),
        "BadAtomInForm must expose its source via Error::source()"
    );
}

// ---------------------------------------------------------------------------
// Extra Display coverage for TermDescription variants not hit elsewhere
// ---------------------------------------------------------------------------

#[test]
fn term_description_nil_display() {
    let desc = TermDescription::Nil;
    assert_eq!(desc.to_string(), "nil");
}

#[test]
fn term_description_float_display() {
    let desc = TermDescription::Float;
    assert_eq!(desc.to_string(), "float");
}

#[test]
fn term_description_map_display() {
    let desc = TermDescription::Map { entries: 2 };
    assert_eq!(desc.to_string(), "map(2)");
}

#[test]
fn term_description_binary_display() {
    let desc = TermDescription::Binary { bytes: 8 };
    assert_eq!(desc.to_string(), "binary(8)");
}

#[test]
fn term_description_bitbinary_display() {
    let desc = TermDescription::BitBinary {
        bytes: 3,
        bits_in_last_byte: 5,
    };
    assert_eq!(desc.to_string(), "bitbinary(21b)");
}

#[test]
fn term_description_pid_port_ref_export_newfun_display() {
    assert_eq!(TermDescription::Pid.to_string(), "pid");
    assert_eq!(TermDescription::Port.to_string(), "port");
    assert_eq!(TermDescription::Reference.to_string(), "reference");
    assert_eq!(TermDescription::Export.to_string(), "export");
    assert_eq!(TermDescription::NewFun.to_string(), "new_fun");
}

// ---------------------------------------------------------------------------
// ParseMarkerInDbgi Display (both arms)
// ---------------------------------------------------------------------------

#[test]
fn parse_marker_error_display() {
    let e = ParseError::ParseMarkerInDbgi {
        kind: erly_syntax::erl_ast::ParseMarker::Error,
    };
    let msg = e.to_string();
    assert!(
        msg.contains("error"),
        "ParseMarkerInDbgi(Error) Display should mention 'error': {msg}"
    );
}

#[test]
fn parse_marker_warning_display() {
    let e = ParseError::ParseMarkerInDbgi {
        kind: erly_syntax::erl_ast::ParseMarker::Warning,
    };
    let msg = e.to_string();
    assert!(
        msg.contains("warning"),
        "ParseMarkerInDbgi(Warning) Display should mention 'warning': {msg}"
    );
}

// ---------------------------------------------------------------------------
// New error variants: ExpectedFloat, IntegerOverflow, InvalidCodepoint
// ---------------------------------------------------------------------------

#[test]
fn expected_float_from_float_expr_position() {
    // {float, 1, not_a_float} -- float slot holds an atom.
    // parse_float_expr -> ExpectedFloat.
    use erly_syntax::erl_ast::parse_expr;
    let bad = tuple(vec![term_atom("float"), small_int(1), term_atom("oops")]);
    match parse_expr(bad) {
        Err(ParseError::ExpectedFloat { .. }) => {}
        other => panic!("expected ExpectedFloat, got {other:?}"),
    }
}

#[test]
fn expected_float_display() {
    let e = ParseError::ExpectedFloat {
        got: TermDescription::Atom("oops".to_owned()),
    };
    let msg = e.to_string();
    assert!(
        msg.contains("expected float"),
        "Display should mention 'expected float': {msg}"
    );
}

#[test]
fn integer_overflow_display() {
    let e = ParseError::IntegerOverflow {
        context: "type_negated_integer",
    };
    let msg = e.to_string();
    assert!(
        msg.contains("overflow"),
        "Display should mention 'overflow': {msg}"
    );
}

#[test]
fn invalid_codepoint_display() {
    let e = ParseError::InvalidCodepoint { value: 0xD800 };
    let msg = e.to_string();
    assert!(
        msg.contains("0xd800") || msg.contains("d800"),
        "Display should include the offending codepoint value: {msg}"
    );
}

#[test]
fn invalid_codepoint_from_surrogate_in_string() {
    // A string codepoint list containing a UTF-16 surrogate (0xD800) is
    // not a valid Unicode codepoint. Our string decoder should return
    // InvalidCodepoint rather than silently dropping or panicking.
    // Construct {file, 1, {[0xD800, ...], 1}} to exercise expect_string.
    let surrogate_list = Term::List {
        elements: vec![Term::SmallInteger(0xD8u8)], // not quite, need i64
        tail: Box::new(Term::Nil),
    };
    // Directly construct a Term::Integer for 0xD800.
    let surrogate_cp = Term::Integer(0xD800);
    let surrogate_string = Term::List {
        elements: vec![surrogate_cp],
        tail: Box::new(Term::Nil),
    };
    let _ = surrogate_list;
    let file_value = tuple(vec![surrogate_string, small_int(1)]);
    let bad = attribute(small_int(1), "file", file_value);
    match parse_form(bad) {
        Err(ParseError::InvalidCodepoint { value: 0xD800 }) => {}
        other => panic!("expected InvalidCodepoint(0xD800), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Anno::default
// ---------------------------------------------------------------------------

#[test]
fn anno_default_is_line_zero() {
    use erly_syntax::erl_ast::Anno;
    let anno = Anno::default();
    assert_eq!(anno.line, 0, "Anno::default() should have line == 0");
    assert!(anno.column.is_none());
    assert!(!anno.generated);
}

// `checked_neg` in `parse_type` defends parsing-time negation of a type-
// position integer literal against overflow at i64::MIN. Triggering the
// path requires a parser-internal `TypeExpr::Integer { value: i64::MIN }`
// that reaches the `-` op arm; constructing that through the public
// `parse_type_expr` entry point requires a richer type-context wrapper
// than the unit-test scaffolding provides. The fix (replacing `-value`
// with `value.checked_neg().ok_or(IntegerOverflow)?`) is direct enough
// that test coverage at the unit level is not load-bearing; the oracle
// exercises the surrounding type-parser machinery on real curated
// sources.

// ---------------------------------------------------------------------------
// NestingTooDeep
// ---------------------------------------------------------------------------

/// `f() -> [1, 1, ..., 1].` with `elements` list elements: the body nests
/// one `cons` per element plus the closing `nil`.
fn function_returning_list(elements: usize) -> Term {
    let one = || small_int(1);
    let mut body = tuple(vec![term_atom("nil"), one()]);
    for _ in 0..elements {
        let head = tuple(vec![term_atom("integer"), one(), one()]);
        body = tuple(vec![term_atom("cons"), one(), head, body]);
    }
    let clause = tuple(vec![
        term_atom("clause"),
        one(),
        Term::Nil,
        Term::Nil,
        list(vec![body]),
    ]);
    tuple(vec![
        term_atom("function"),
        one(),
        term_atom("f"),
        small_int(0),
        list(vec![clause]),
    ])
}

/// `-type t() :: [[...[integer()]...]].` with `levels` list types.
fn nested_list_type(levels: usize) -> Term {
    let one = || small_int(1);
    let mut ty = tuple(vec![
        term_atom("type"),
        one(),
        term_atom("integer"),
        Term::Nil,
    ]);
    for _ in 0..levels {
        ty = tuple(vec![
            term_atom("type"),
            one(),
            term_atom("list"),
            list(vec![ty]),
        ]);
    }
    attribute(one(), "type", tuple(vec![term_atom("t"), ty, Term::Nil]))
}

#[test]
fn nesting_up_to_the_limit_parses_and_past_it_is_an_error() {
    let limit = erly_syntax::MAX_NESTING_DEPTH;
    // An unoptimized build needs several times the stack per level that an
    // optimized one does, so give the reader room under any profile.
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let form = parse_form(function_returning_list(limit - 1)).unwrap();
            assert!(print_form(&form).starts_with("f() ->"));

            let err = parse_form(function_returning_list(limit)).unwrap_err();
            assert!(
                matches!(err, ParseError::NestingTooDeep { limit: l } if l == limit),
                "{err:?}"
            );

            parse_form(nested_list_type(limit - 1)).unwrap();
            let err = parse_form(nested_list_type(limit)).unwrap_err();
            assert!(
                matches!(err, ParseError::NestingTooDeep { limit: l } if l == limit),
                "{err:?}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
