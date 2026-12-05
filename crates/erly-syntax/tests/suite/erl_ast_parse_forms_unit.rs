// Per-form and per-Anno unit tests for the erly-erl-ast parser.
//
// Each test constructs a hand-assembled `Term` matching an absform wire shape
// and asserts the expected `Form` or `ParseError`.  No I/O; no compiled BEAM
// bytes.  Real-fixture and oracle suites live in tests/realotp/.
//
// The construction helpers at the top of the file mirror the absform wire
// shapes OTP's compiler emits (`erl_parse.yrl` in the pinned OTP source).

use erly_etf::Term;
use erly_symbols::Atom;
use erly_syntax::erl_ast::{
    Anno, AnnoError, EndLocation, ParseError, ParseMarker, TypeExpr, parse_form, parse_forms,
};
use erly_syntax::erl_ast::{Form, FunRef};

// ---------------------------------------------------------------------------
// Construction helpers
// ---------------------------------------------------------------------------

fn term_atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn small_int(n: u8) -> Term {
    Term::SmallInteger(n)
}

fn int_i32(n: i32) -> Term {
    Term::Integer(n)
}

/// A positive `BigInt` from little-endian base-256 digits.
fn bigint(digits: Vec<u8>) -> Term {
    Term::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits,
    })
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

fn nil() -> Term {
    Term::Nil
}

/// Build `{attribute, Anno, AttrName, Value}`.
fn attribute(anno: Term, attr: &str, value: Term) -> Term {
    tuple(vec![term_atom("attribute"), anno, term_atom(attr), value])
}

/// Build `{Name, Arity}` for fun-ref lists.
fn fun_ref_term(name: &str, arity: u8) -> Term {
    tuple(vec![term_atom(name), small_int(arity)])
}

// ---------------------------------------------------------------------------
// Anno shape tests
// ---------------------------------------------------------------------------

#[test]
fn anno_bare_integer() {
    let form = parse_form(tuple(vec![term_atom("eof"), small_int(42)])).unwrap();
    assert_eq!(
        form,
        Form::Eof {
            anno: Anno::new(42)
        }
    );
}

#[test]
fn anno_line_column_tuple() {
    // {attribute, {1, 5}, module, foo}
    let anno_term = tuple(vec![small_int(1), small_int(5)]);
    let form = parse_form(attribute(anno_term, "module", term_atom("foo"))).unwrap();
    let expected_anno = Anno::new(1).with_column(5);
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("foo"),
            anno: expected_anno
        }
    );
}

#[test]
fn anno_proplist_location_bare_line() {
    // [{location, 7}]
    let anno_term = list(vec![tuple(vec![term_atom("location"), small_int(7)])]);
    let form = parse_form(attribute(anno_term, "module", term_atom("m"))).unwrap();
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: Anno::new(7)
        }
    );
}

#[test]
fn anno_proplist_location_line_col() {
    // [{location, {3, 10}}]
    let loc = tuple(vec![small_int(3), small_int(10)]);
    let anno_term = list(vec![tuple(vec![term_atom("location"), loc])]);
    let form = parse_form(attribute(anno_term, "module", term_atom("m"))).unwrap();
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: Anno::new(3).with_column(10),
        }
    );
}

#[test]
fn anno_proplist_generated_and_record() {
    // [{location, 1}, {generated, true}, {record, true}]
    let anno_term = list(vec![
        tuple(vec![term_atom("location"), small_int(1)]),
        tuple(vec![term_atom("generated"), term_atom("true")]),
        tuple(vec![term_atom("record"), term_atom("true")]),
    ]);
    let form = parse_form(attribute(anno_term, "module", term_atom("m"))).unwrap();
    let expected = Anno::new(1).with_generated(true).with_record(true);
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: expected
        }
    );
}

#[test]
fn anno_proplist_file_and_text() {
    // [{location, 1}, {file, "foo.erl"}, {text, "foo"}]
    // file is a character list: [102, 111, 111, 46, 101, 114, 108]
    let file_chars: Vec<Term> = "foo.erl".bytes().map(small_int).collect();
    let text_chars: Vec<Term> = "foo".bytes().map(small_int).collect();
    let anno_term = list(vec![
        tuple(vec![term_atom("location"), small_int(1)]),
        tuple(vec![term_atom("file"), list(file_chars)]),
        tuple(vec![term_atom("text"), list(text_chars)]),
    ]);
    let form = parse_form(attribute(anno_term, "module", term_atom("m"))).unwrap();
    let expected = Anno::new(1)
        .with_file("foo.erl".to_owned())
        .with_text("foo".to_owned());
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: expected
        }
    );
}

#[test]
fn anno_proplist_end_location_bare_line() {
    let anno_term = list(vec![
        tuple(vec![term_atom("location"), small_int(1)]),
        tuple(vec![term_atom("end_location"), small_int(5)]),
    ]);
    let form = parse_form(attribute(anno_term, "module", term_atom("m"))).unwrap();
    let expected = Anno::new(1).with_end_location(EndLocation {
        line: 5,
        column: None,
    });
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: expected
        }
    );
}

#[test]
fn anno_proplist_end_location_line_col() {
    let end_loc = tuple(vec![small_int(5), small_int(3)]);
    let anno_term = list(vec![
        tuple(vec![term_atom("location"), small_int(1)]),
        tuple(vec![term_atom("end_location"), end_loc]),
    ]);
    let form = parse_form(attribute(anno_term, "module", term_atom("m"))).unwrap();
    let expected = Anno::new(1).with_end_location(EndLocation {
        line: 5,
        column: Some(3),
    });
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: expected
        }
    );
}

#[test]
fn anno_negative_line_error() {
    let form_term = tuple(vec![term_atom("eof"), int_i32(-1)]);
    match parse_form(form_term) {
        Err(ParseError::BadAnnotation {
            source: AnnoError::NegativeLine { value: -1 },
        }) => {}
        other => panic!("expected BadAnnotation(NegativeLine), got {other:?}"),
    }
}

#[test]
fn anno_repeated_location_keeps_the_first() {
    // OTP reads the location with lists:keyfind, so the first entry
    // wins and a later one is ignored entirely.
    let loc = tuple(vec![small_int(4), small_int(9)]);
    let anno_term = list(vec![
        tuple(vec![term_atom("location"), loc]),
        tuple(vec![term_atom("location"), small_int(7)]),
    ]);
    let form = parse_form(attribute(anno_term, "module", term_atom("m"))).unwrap();
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: Anno::new(4).with_column(9)
        }
    );
}

#[test]
fn anno_repeated_location_validates_every_entry() {
    // OTP validates each entry (is_anno2/2) while keyfind selects the
    // first, so a malformed later location is an error even though the
    // first would have won.
    let loc = tuple(vec![small_int(4), small_int(9)]);
    let anno_term = list(vec![
        tuple(vec![term_atom("location"), loc]),
        tuple(vec![term_atom("location"), term_atom("bad")]),
    ]);
    match parse_form(attribute(anno_term, "module", term_atom("m"))) {
        Err(ParseError::BadAnnotation {
            source: AnnoError::BadProperty { key: "location" },
        }) => {}
        other => panic!("expected BadAnnotation(BadProperty(location)), got {other:?}"),
    }
}

#[test]
fn anno_text_rejects_binary_carrier() {
    // OTP's text domain is a charlist only (is_anno2/2 -> is_string/1);
    // a binary is not valid token text.
    let anno_term = list(vec![
        tuple(vec![term_atom("location"), small_int(1)]),
        tuple(vec![term_atom("text"), Term::Binary(b"t".to_vec())]),
    ]);
    match parse_form(attribute(anno_term, "module", term_atom("m"))) {
        Err(ParseError::BadAnnotation {
            source: AnnoError::BadProperty { key: "text" },
        }) => {}
        other => panic!("expected BadAnnotation(BadProperty(text)), got {other:?}"),
    }
}

#[test]
fn anno_file_binary_must_be_utf8() {
    // A filename binary is accepted (file:name_all() admits binaries),
    // but the stored DTO field is a UTF-8 String, so non-UTF-8 bytes
    // surface as a typed error instead of a lossy path.
    let ok = list(vec![
        tuple(vec![term_atom("location"), small_int(1)]),
        tuple(vec![term_atom("file"), Term::Binary(b"f.erl".to_vec())]),
    ]);
    let form = parse_form(attribute(ok, "module", term_atom("m"))).unwrap();
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: Anno::new(1).with_file("f.erl".to_owned())
        }
    );

    let bad = list(vec![
        tuple(vec![term_atom("location"), small_int(1)]),
        tuple(vec![term_atom("file"), Term::Binary(vec![0xFF])]),
    ]);
    match parse_form(attribute(bad, "module", term_atom("m"))) {
        Err(ParseError::BadAnnotation {
            source: AnnoError::BadProperty { key: "file" },
        }) => {}
        other => panic!("expected BadAnnotation(BadProperty(file)), got {other:?}"),
    }
}

#[test]
fn anno_proplist_scalar_location_clears_earlier_column() {
    // A scalar location carries no column per erl_anno; a column seen
    // earlier in the property list must not leak into the result.
    let anno_term = list(vec![
        tuple(vec![term_atom("column"), small_int(9)]),
        tuple(vec![term_atom("location"), small_int(7)]),
    ]);
    let form = parse_form(attribute(anno_term, "module", term_atom("m"))).unwrap();
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: Anno::new(7)
        }
    );
}

#[test]
fn anno_proplist_accepts_bigint_coordinates() {
    // erl_anno lines and columns are non_neg/pos integers; a value that
    // reached a BigInt carrier but fits must decode like any other.
    let loc = tuple(vec![bigint(vec![3]), bigint(vec![10])]);
    let anno_term = list(vec![tuple(vec![term_atom("location"), loc])]);
    let form = parse_form(attribute(anno_term, "module", term_atom("m"))).unwrap();
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: Anno::new(3).with_column(10)
        }
    );
}

#[test]
fn anno_bare_bigint_line() {
    let form = parse_form(tuple(vec![term_atom("eof"), bigint(vec![42])])).unwrap();
    assert_eq!(
        form,
        Form::Eof {
            anno: Anno::new(42)
        }
    );
}

#[test]
fn anno_rejects_zero_bigint_column() {
    let loc = tuple(vec![bigint(vec![3]), bigint(vec![0])]);
    let anno_term = list(vec![tuple(vec![term_atom("location"), loc])]);
    match parse_form(attribute(anno_term, "module", term_atom("m"))) {
        Err(ParseError::BadAnnotation {
            source: AnnoError::BadColumn { value: 0 },
        }) => {}
        other => panic!("expected BadAnnotation(BadColumn {{ 0 }}), got {other:?}"),
    }
}

#[test]
fn anno_rejects_oversized_bigint_line() {
    // 2^128 - 1 does not fit i64, let alone u32; the decoder must
    // report the width error, not a wrapped line value.
    let anno_term = list(vec![tuple(vec![
        term_atom("location"),
        bigint(vec![0xff; 16]),
    ])]);
    match parse_form(attribute(anno_term, "module", term_atom("m"))) {
        Err(ParseError::BadIntegerWidth { context: "line" }) => {}
        other => panic!("expected BadIntegerWidth(line), got {other:?}"),
    }
}

#[test]
fn file_attribute_rejects_oversized_bigint_line() {
    // The -file line goes through the shared i64 conversion; an
    // oversized magnitude must surface as BadIntegerWidth.
    let value = tuple(vec![
        Term::Binary(b"f.erl".to_vec()),
        bigint(vec![0xff; 16]),
    ]);
    let form_term = attribute(small_int(1), "file", value);
    match parse_form(form_term) {
        Err(ParseError::BadIntegerWidth {
            context: "file_line",
        }) => {}
        other => panic!("expected BadIntegerWidth(file_line), got {other:?}"),
    }
}

#[test]
fn anno_proplist_unknown_key_ignored() {
    // Unknown keys must be silently dropped.
    let anno_term = list(vec![
        tuple(vec![term_atom("location"), small_int(2)]),
        tuple(vec![
            term_atom("totally_unknown_key"),
            term_atom("whatever"),
        ]),
    ]);
    let form = parse_form(attribute(anno_term, "module", term_atom("m"))).unwrap();
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("m"),
            anno: Anno::new(2)
        }
    );
}

#[test]
fn anno_improper_list_reports_bad_annotation() {
    // An ANNO proplist with a non-Nil tail is an unrecognised annotation
    // shape: it must surface through BadAnnotation like every other
    // malformed ANNO, not as a generic ExpectedList.
    let improper = Term::List {
        elements: vec![tuple(vec![term_atom("location"), small_int(2)])],
        tail: Box::new(term_atom("garbage")),
    };
    match parse_form(attribute(improper, "module", term_atom("m"))) {
        Err(ParseError::BadAnnotation {
            source: AnnoError::UnrecognisedShape,
        }) => {}
        other => panic!("expected BadAnnotation(UnrecognisedShape), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// module attribute
// ---------------------------------------------------------------------------

#[test]
fn module_attribute_form() {
    // {attribute, 1, module, foo}
    let term = attribute(small_int(1), "module", term_atom("foo"));
    let form = parse_form(term).unwrap();
    assert_eq!(
        form,
        Form::Module {
            name: Atom::known("foo"),
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// parse_forms -- Module-level invariants
// ---------------------------------------------------------------------------

#[test]
fn module_attribute_missing() {
    // A form list with no -module attribute.
    let forms = list(vec![tuple(vec![term_atom("eof"), small_int(1)])]);
    match parse_forms(forms) {
        Err(ParseError::ModuleAttributeMissing) => {}
        other => panic!("expected ModuleAttributeMissing, got {other:?}"),
    }
}

#[test]
fn duplicate_module_attribute() {
    let mod_form = attribute(small_int(1), "module", term_atom("a"));
    let mod_form2 = attribute(small_int(2), "module", term_atom("b"));
    let forms = list(vec![mod_form, mod_form2]);
    match parse_forms(forms) {
        Err(ParseError::DuplicateModuleAttribute) => {}
        other => panic!("expected DuplicateModuleAttribute, got {other:?}"),
    }
}

#[test]
fn empty_form_list_missing_module() {
    match parse_forms(nil()) {
        Err(ParseError::ModuleAttributeMissing) => {}
        other => panic!("expected ModuleAttributeMissing, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// export attribute
// ---------------------------------------------------------------------------

#[test]
fn export_form() {
    // {attribute, 1, export, [{f, 0}, {g, 1}]}
    let value = list(vec![fun_ref_term("f", 0), fun_ref_term("g", 1)]);
    let term = attribute(small_int(1), "export", value);
    let form = parse_form(term).unwrap();
    assert_eq!(
        form,
        Form::Export {
            entries: vec![
                FunRef {
                    name: Atom::known("f"),
                    arity: 0
                },
                FunRef {
                    name: Atom::known("g"),
                    arity: 1
                },
            ],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn export_empty_list() {
    let term = attribute(small_int(1), "export", nil());
    let form = parse_form(term).unwrap();
    assert_eq!(
        form,
        Form::Export {
            entries: vec![],
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// import attribute
// ---------------------------------------------------------------------------

#[test]
fn import_form() {
    // {attribute, 1, import, {lists, [{map, 2}]}}
    let value = tuple(vec![term_atom("lists"), list(vec![fun_ref_term("map", 2)])]);
    let term = attribute(small_int(1), "import", value);
    let form = parse_form(term).unwrap();
    assert_eq!(
        form,
        Form::Import {
            module: Atom::known("lists"),
            entries: vec![FunRef {
                name: Atom::known("map"),
                arity: 2
            }],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn import_record_form() {
    // {attribute, 1, import_record, {m, [r, s]}}
    let value = tuple(vec![
        term_atom("m"),
        list(vec![term_atom("r"), term_atom("s")]),
    ]);
    let term = attribute(small_int(1), "import_record", value);
    let form = parse_form(term).unwrap();
    assert_eq!(
        form,
        Form::ImportRecord {
            module: Atom::known("m"),
            entries: vec![Atom::known("r"), Atom::known("s")],
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// file attribute
// ---------------------------------------------------------------------------

#[test]
fn file_form() {
    // {attribute, 1, file, {"foo.erl", 7}}: the directive's own line (7)
    // and the enclosing annotation's line (1) are independent sources, and
    // the parsed form must take each field from its own source.
    let path_chars: Vec<Term> = "foo.erl".bytes().map(small_int).collect();
    let value = tuple(vec![list(path_chars), small_int(7)]);
    let term = attribute(small_int(1), "file", value);
    let form = parse_form(term).unwrap();
    assert_eq!(
        form,
        Form::File {
            path: "foo.erl".to_owned(),
            line: 7,
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// behaviour / behavior attribute
// ---------------------------------------------------------------------------

#[test]
fn behaviour_form_british_spelling() {
    // {attribute, 1, behaviour, gen_server}
    let term = attribute(small_int(1), "behaviour", term_atom("gen_server"));
    let form = parse_form(term).unwrap();
    assert_eq!(
        form,
        Form::Behaviour {
            name: Atom::known("gen_server"),
            attribute_atom: Atom::known("behaviour"),
            anno: Anno::new(1),
        }
    );
}

#[test]
fn behavior_form_american_spelling() {
    // {attribute, 1, behavior, gen_server}
    let term = attribute(small_int(1), "behavior", term_atom("gen_server"));
    let form = parse_form(term).unwrap();
    assert_eq!(
        form,
        Form::Behaviour {
            name: Atom::known("gen_server"),
            attribute_atom: Atom::known("behavior"),
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// compile attribute
// ---------------------------------------------------------------------------

#[test]
fn compile_form() {
    // {attribute, 1, compile, [debug_info]}
    let opts = list(vec![term_atom("debug_info")]);
    let term = attribute(small_int(1), "compile", opts.clone());
    let form = parse_form(term).unwrap();
    assert_eq!(
        form,
        Form::Compile {
            options: opts,
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// wild attribute
// ---------------------------------------------------------------------------

#[test]
fn wild_attribute_form() {
    // {attribute, 1, vsn, my_custom_value}: an attribute with no
    // dedicated form arm is passed through as a wild attribute.
    let value = term_atom("my_custom_value");
    let term = attribute(small_int(1), "vsn", value.clone());
    let form = parse_form(term).unwrap();
    assert_eq!(
        form,
        Form::WildAttribute {
            name: Atom::known("vsn"),
            value,
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// eof form
// ---------------------------------------------------------------------------

#[test]
fn eof_form() {
    // {eof, 1}
    let term = tuple(vec![term_atom("eof"), small_int(1)]);
    let form = parse_form(term).unwrap();
    assert_eq!(form, Form::Eof { anno: Anno::new(1) });
}

// ---------------------------------------------------------------------------
// {error, _} and {warning, _} parse markers
// ---------------------------------------------------------------------------

#[test]
fn parse_marker_error_form() {
    // {error, {1, erl_parse, ["syntax error", ...]}}
    let inner = tuple(vec![small_int(1), term_atom("erl_parse"), nil()]);
    let term = tuple(vec![term_atom("error"), inner]);
    match parse_form(term) {
        Err(ParseError::ParseMarkerInDbgi {
            kind: ParseMarker::Error,
        }) => {}
        other => panic!("expected ParseMarkerInDbgi(Error), got {other:?}"),
    }
}

#[test]
fn parse_marker_warning_form() {
    // {warning, {1, erl_lint, ["undeclared var", ...]}}
    let inner = tuple(vec![small_int(1), term_atom("erl_lint"), nil()]);
    let term = tuple(vec![term_atom("warning"), inner]);
    match parse_form(term) {
        Err(ParseError::ParseMarkerInDbgi {
            kind: ParseMarker::Warning,
        }) => {}
        other => panic!("expected ParseMarkerInDbgi(Warning), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// parse_forms integration: well-formed module
// ---------------------------------------------------------------------------

#[test]
fn parse_forms_simple_module() {
    // [-module(foo), -export([]), {eof, 3}]
    let mod_form = attribute(small_int(1), "module", term_atom("foo"));
    let exp_form = attribute(small_int(2), "export", nil());
    let eof_form = tuple(vec![term_atom("eof"), small_int(3)]);
    let forms = list(vec![mod_form, exp_form, eof_form]);

    let module = parse_forms(forms).unwrap();
    assert_eq!(module.name, Atom::known("foo"));
    assert_eq!(module.forms.len(), 3);
    assert!(matches!(module.forms[0], Form::Module { .. }));
    assert!(matches!(module.forms[1], Form::Export { .. }));
    assert!(matches!(module.forms[2], Form::Eof { .. }));
}

// ---------------------------------------------------------------------------
// Negative paths added to close the review's coverage gaps
// ---------------------------------------------------------------------------

#[test]
fn attribute_wrong_arity() {
    // Three-element {attribute, 1, module} -- missing Value.
    let bad = tuple(vec![
        term_atom("attribute"),
        small_int(1),
        term_atom("module"),
    ]);
    match parse_form(bad) {
        Err(ParseError::WrongArity {
            expected: 4,
            expected_alt: None,
            got: 3,
            form: "attribute",
        }) => {}
        other => panic!("expected WrongArity for attribute, got {other:?}"),
    }
}

#[test]
fn attribute_non_atom_name() {
    // {attribute, 1, 42, foo} -- AttrName slot holds an integer.
    let bad = tuple(vec![
        term_atom("attribute"),
        small_int(1),
        small_int(42),
        term_atom("foo"),
    ]);
    match parse_form(bad) {
        Err(ParseError::ExpectedAtom { got }) => {
            assert_eq!(
                got.to_string(),
                "integer",
                "diagnostic names the non-atom term"
            );
        }
        other => panic!("expected ExpectedAtom for attribute name, got {other:?}"),
    }
}

#[test]
fn import_non_tuple_value_reports_expected_tuple() {
    // {attribute, 1, import, foo} -- value should be a 2-tuple, not an atom.
    let bad = attribute(small_int(1), "import", term_atom("foo"));
    match parse_form(bad) {
        Err(ParseError::ExpectedTuple { got }) => {
            assert_eq!(
                got.to_string(),
                "atom(foo)",
                "diagnostic names the atom value"
            );
        }
        other => panic!("expected ExpectedTuple for import value, got {other:?}"),
    }
}

#[test]
fn fun_ref_arity_overflow_via_bigint() {
    // {attribute, 1, export, [{huge, BigInt(2^40)}]} -- BigInt arity that
    // exceeds u32 surfaces as BadIntegerWidth, not ExpectedInteger.
    use erly_etf::{BigInt, Sign};
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        // Little-endian base-256: 2^40 = 0x01_00_00_00_00_00 (6 bytes).
        digits: vec![0, 0, 0, 0, 0, 1],
    });
    let entry = tuple(vec![term_atom("huge"), big]);
    let bad = attribute(small_int(1), "export", list(vec![entry]));
    match parse_form(bad) {
        Err(ParseError::BadIntegerWidth {
            context: "arity", ..
        }) => {}
        other => panic!("expected BadIntegerWidth for arity overflow, got {other:?}"),
    }
}

#[test]
fn malformed_record_value_reports_expected_tuple() {
    // {attribute, 1, record, bad_atom}: the value must be a 2-tuple;
    // a non-tuple value surfaces as ExpectedTuple.
    let bad = attribute(small_int(1), "record", term_atom("bad_atom"));
    match parse_form(bad) {
        Err(ParseError::ExpectedTuple { .. }) => {}
        other => panic!("expected ExpectedTuple for malformed record value, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Form::NativeRecord
// ---------------------------------------------------------------------------

/// Build `{attribute, ANNO, native_record, {Name, [Fields...]}}`.
fn native_record_attr(anno: Term, name: &str, fields: Vec<Term>) -> Term {
    let value = tuple(vec![term_atom(name), list(fields)]);
    attribute(anno, "native_record", value)
}

/// Build `{record_field, ANNO, {atom, _, Name}}` -- no default.
fn record_field_no_default(anno: Term, name: &str) -> Term {
    let name_term = tuple(vec![term_atom("atom"), anno.clone(), term_atom(name)]);
    tuple(vec![term_atom("record_field"), anno, name_term])
}

#[test]
fn native_record_no_fields() {
    // {attribute, 1, native_record, {point, []}}
    let term = native_record_attr(small_int(1), "point", vec![]);
    let got = parse_form(term).unwrap();
    match got {
        Form::NativeRecord { name, fields, anno } => {
            assert_eq!(name.as_str(), "point");
            assert_eq!(fields.len(), 0);
            assert_eq!(anno, Anno::new(1));
        }
        other => panic!("expected NativeRecord, got {other:?}"),
    }
}

#[test]
fn native_record_with_named_fields() {
    // {attribute, 1, native_record, {point, [{record_field,1,{atom,1,x}},
    //                                         {record_field,1,{atom,1,y}}]}}
    let fx = record_field_no_default(small_int(1), "x");
    let fy = record_field_no_default(small_int(1), "y");
    let term = native_record_attr(small_int(1), "point", vec![fx, fy]);
    let got = parse_form(term).unwrap();
    match got {
        Form::NativeRecord { name, fields, .. } => {
            assert_eq!(name.as_str(), "point");
            assert_eq!(fields.len(), 2);
            assert_eq!(fields[0].name.as_str(), "x");
            assert_eq!(fields[1].name.as_str(), "y");
            assert!(fields[0].default.is_none());
            assert!(fields[0].field_type.is_none());
        }
        other => panic!("expected NativeRecord, got {other:?}"),
    }
}

#[test]
fn native_record_with_typed_field() {
    // {attribute, 1, native_record,
    //   {point, [{typed_record_field,
    //              {record_field,1,{atom,1,x}},
    //              {type,1,integer,[]}}]}}
    let field = record_field_no_default(small_int(1), "x");
    let field_type = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("integer"),
        list(vec![]),
    ]);
    let typed_field = tuple(vec![term_atom("typed_record_field"), field, field_type]);
    let term = native_record_attr(small_int(1), "point", vec![typed_field]);
    let got = parse_form(term).unwrap();
    match got {
        Form::NativeRecord { fields, .. } => {
            assert_eq!(fields.len(), 1);
            assert_eq!(fields[0].name.as_str(), "x");
            assert!(fields[0].default.is_none());
            // The declared type expression is preserved, not just noted
            // as present.
            assert_eq!(
                fields[0].field_type,
                Some(TypeExpr::Call {
                    module: None,
                    name: Atom::known("integer"),
                    args: vec![],
                    anno: Anno::new(1),
                })
            );
        }
        other => panic!("expected NativeRecord, got {other:?}"),
    }
}

#[test]
fn native_record_falls_through_to_dedicated_variant_not_wild() {
    // Confirms the dispatch arm exists and routes to NativeRecord,
    // not WildAttribute.
    let term = native_record_attr(small_int(2), "native_thing", vec![]);
    match parse_form(term).unwrap() {
        Form::NativeRecord { .. } => {}
        Form::WildAttribute { .. } => panic!("native_record fell through to WildAttribute"),
        other => panic!("unexpected form: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Role contracts: discriminators and cross-field consistency
// ---------------------------------------------------------------------------

/// Build `{clause, ANNO, Patterns, Guards, Body}`.
fn clause_term(anno: Term, patterns: Vec<Term>, body: Vec<Term>) -> Term {
    tuple(vec![
        term_atom("clause"),
        anno,
        list(patterns),
        list(vec![]),
        list(body),
    ])
}

fn var_pattern(anno: Term, name: &str) -> Term {
    tuple(vec![term_atom("var"), anno, term_atom(name)])
}

fn atom_body(anno: Term, a: &str) -> Term {
    tuple(vec![term_atom("atom"), anno, term_atom(a)])
}

#[test]
fn function_form_rejects_empty_clause_list() {
    let form_term = tuple(vec![
        term_atom("function"),
        small_int(1),
        term_atom("f"),
        small_int(0),
        list(vec![]),
    ]);
    match parse_form(form_term) {
        Err(ParseError::ExpectedNonEmptyList { form: "function" }) => {}
        other => panic!("expected ExpectedNonEmptyList(function), got {other:?}"),
    }
}

#[test]
fn function_form_rejects_clause_arity_mismatch() {
    // Declared arity 2, but the clause head binds one pattern.
    let clause = clause_term(
        small_int(2),
        vec![var_pattern(small_int(2), "A")],
        vec![atom_body(small_int(2), "ok")],
    );
    let form_term = tuple(vec![
        term_atom("function"),
        small_int(1),
        term_atom("f"),
        small_int(2),
        list(vec![clause]),
    ]);
    match parse_form(form_term) {
        Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: 1,
            form: "function_clause",
        }) => {}
        other => panic!("expected WrongArity(2, 1, function_clause), got {other:?}"),
    }
}

#[test]
fn spec_name_non_tuple_reports_expected_tuple() {
    // {attribute, 1, spec, {f, []}}: the name spec is a bare atom, a
    // shape error, not a zero-width tuple.
    let value = tuple(vec![term_atom("f"), list(vec![])]);
    let form_term = attribute(small_int(1), "spec", value);
    match parse_form(form_term) {
        Err(ParseError::ExpectedTuple { got }) => {
            assert_eq!(got.to_string(), "atom(f)");
        }
        other => panic!("expected ExpectedTuple, got {other:?}"),
    }
}

#[test]
fn callback_container_error_labels_callback() {
    // A malformed -callback container must report the callback kind,
    // not the shared decoder's spec label.
    let value = tuple(vec![term_atom("f"), list(vec![]), term_atom("extra")]);
    let form_term = attribute(small_int(1), "callback", value);
    match parse_form(form_term) {
        Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: 3,
            form: "callback",
        }) => {}
        other => panic!("expected WrongArity(2, 3, callback), got {other:?}"),
    }
}

#[test]
fn spec_name_four_tuple_diagnostic_names_both_widths() {
    // A 4-tuple name spec fits neither accepted width; the rendered
    // diagnostic must say both.
    let name_spec = tuple(vec![
        term_atom("m"),
        term_atom("f"),
        small_int(1),
        term_atom("extra"),
    ]);
    let value = tuple(vec![name_spec, list(vec![])]);
    let form_term = attribute(small_int(1), "spec", value);
    match parse_form(form_term) {
        Err(err @ ParseError::WrongArity { .. }) => {
            assert_eq!(err.to_string(), "spec_name: expected arity 2 or 3, got 4");
        }
        other => panic!("expected WrongArity, got {other:?}"),
    }
}

#[test]
fn callback_arity_error_uses_callback_context() {
    // A negative arity inside a -callback name-spec reports the
    // callback's arity context, not the shared spec one.
    let name_spec = tuple(vec![term_atom("f"), int_i32(-1)]);
    let value = tuple(vec![name_spec, list(vec![])]);
    let form_term = attribute(small_int(1), "callback", value);
    match parse_form(form_term) {
        Err(ParseError::BadIntegerWidth {
            context: "callback_arity",
        }) => {}
        other => panic!("expected BadIntegerWidth(callback_arity), got {other:?}"),
    }
}

#[test]
fn record_field_typed_wrapper_rejects_wrong_inner_tag() {
    // {attribute, 1, record, {r, [{typed_record_field,
    //   {ann_type, 2, {atom,2,a}, {atom,2,b}}, {atom, 3, t}}]}}: the
    // inner term must carry the record_field discriminator, not just a
    // compatible arity. The pre-fix reader accepted exactly this
    // ann_type payload as a field named `a` with default `b`.
    let inner = tuple(vec![
        term_atom("ann_type"),
        small_int(2),
        tuple(vec![term_atom("atom"), small_int(2), term_atom("a")]),
        tuple(vec![term_atom("atom"), small_int(2), term_atom("b")]),
    ]);
    let field_type = tuple(vec![term_atom("atom"), small_int(3), term_atom("t")]);
    let field = tuple(vec![term_atom("typed_record_field"), inner, field_type]);
    let value = tuple(vec![term_atom("r"), list(vec![field])]);
    let form_term = attribute(small_int(1), "record", value);
    match parse_form(form_term) {
        Err(ParseError::UnknownFormTag { tag }) => assert_eq!(tag.as_str(), "ann_type"),
        other => panic!("expected UnknownFormTag(ann_type), got {other:?}"),
    }
}
