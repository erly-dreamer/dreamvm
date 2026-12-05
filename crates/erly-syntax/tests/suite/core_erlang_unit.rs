//! Unit tests for the `core_erlang` module of `erly-syntax`.
//!
//! Per-error-variant tests verify that each `CoreErlangError` variant is
//! reachable via `from_term`. Happy-path in-memory `from_term` tests verify
//! that correctly-shaped c_module terms decode without error. Round-trip
//! tests against the Core text grammar live in the OTP test suite.

use erly_etf::Term;
use erly_symbols::Atom;
use erly_syntax::core_erlang::{Cerl, CoreErlangError, from_term, render};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn nil() -> Term {
    Term::Nil
}

fn c_literal_atom(s: &str) -> Term {
    Term::Tuple(vec![atom_term("c_literal"), nil(), atom_term(s)])
}

fn c_var_atom(name: &str) -> Term {
    Term::Tuple(vec![atom_term("c_var"), nil(), atom_term(name)])
}

fn c_var_fname(name: &str, arity: u8) -> Term {
    Term::Tuple(vec![
        atom_term("c_var"),
        nil(),
        Term::Tuple(vec![atom_term(name), Term::SmallInteger(arity)]),
    ])
}

fn c_fun_0(body: Term) -> Term {
    Term::Tuple(vec![atom_term("c_fun"), nil(), nil(), body])
}

fn proper_list(items: Vec<Term>) -> Term {
    if items.is_empty() {
        nil()
    } else {
        Term::List {
            elements: items,
            tail: Box::new(nil()),
        }
    }
}

fn export_c_var(name: &str, arity: u8) -> Term {
    Term::Tuple(vec![
        atom_term("c_var"),
        nil(),
        Term::Tuple(vec![atom_term(name), Term::SmallInteger(arity)]),
    ])
}

fn def_pair(name: &str, arity: u8, body: Term) -> Term {
    Term::Tuple(vec![export_c_var(name, arity), body])
}

/// Build a minimal c_module term with one def whose body is `body`.
fn module_with_body(mod_name: &str, fn_name: &str, body: Term) -> Term {
    Term::Tuple(vec![
        atom_term("c_module"),
        nil(),
        c_literal_atom(mod_name),
        proper_list(vec![export_c_var(fn_name, 0)]),
        nil(), // attrs
        proper_list(vec![def_pair(fn_name, 0, c_fun_0(body))]),
    ])
}

#[test]
fn render_preserves_external_fun_identity() {
    let export = Term::Export(erly_etf::Export {
        module: Atom::known("erlang"),
        function: Atom::known("length"),
        arity: 1,
    });
    let literal = Term::Tuple(vec![atom_term("c_literal"), nil(), export]);
    let module = from_term(&module_with_body("m", "f", literal)).unwrap();
    let source = render(&module).unwrap();
    assert!(source.contains("fun 'erlang':'length'/1"), "{source}");
}

#[test]
fn render_resolves_empty_list_segments_in_literals_and_annotations() {
    let list = Term::List {
        elements: vec![],
        tail: Box::new(atom_term("tail")),
    };
    let literal = Term::Tuple(vec![atom_term("c_literal"), nil(), list.clone()]);
    let mut module = from_term(&module_with_body("m", "f", literal)).unwrap();
    module.anno.push(list);
    let source = render(&module).unwrap();
    assert_eq!(source.matches("'tail'").count(), 2, "{source}");
    assert!(!source.contains("[|"), "{source}");
}

#[test]
fn render_tallies_a_wide_literal_list_on_a_small_stack() {
    let literal = Term::Tuple(vec![
        atom_term("c_literal"),
        nil(),
        proper_list(vec![Term::SmallInteger(1); 8192]),
    ]);
    let module = from_term(&module_with_body("m", "f", literal)).unwrap();
    let source = std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || render(&module).unwrap())
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(source.matches("1,").count(), 8191);
}

#[test]
fn render_spells_variables_like_core_pp() {
    let tuple = Term::Tuple(vec![
        atom_term("c_tuple"),
        nil(),
        proper_list(vec![
            c_var_atom("Value"),
            c_var_atom("_tmp"),
            c_var_atom("@r0"),
            c_var_atom("plain"),
            c_var_atom("\u{c9}tat"),
            Term::Tuple(vec![atom_term("c_var"), nil(), Term::SmallInteger(12)]),
        ]),
    ]);
    let module = from_term(&module_with_body("m", "f", tuple)).unwrap();
    let source = render(&module).unwrap();
    assert!(
        source.contains("{Value,_X_tmp,_@r0,_plain,_\u{c9}tat,_12}"),
        "{source}"
    );
}

#[test]
fn render_rejects_unspellable_variable_names() {
    for name in [
        atom_term("12"),
        atom_term("name-with-hyphen"),
        atom_term("\u{100}"),
        Term::Integer(-12),
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: vec![0, 0, 1],
        }),
    ] {
        let var = Term::Tuple(vec![atom_term("c_var"), nil(), name]);
        let module = from_term(&module_with_body("m", "f", var)).unwrap();
        assert!(matches!(
            render(&module),
            Err(CoreErlangError::BadShape { node: "c_var", .. })
        ));
    }
}

#[test]
fn render_rejects_unspellable_map_forms() {
    let pair = Term::Tuple(vec![
        atom_term("c_map_pair"),
        nil(),
        c_literal_atom("unknown"),
        c_literal_atom("key"),
        c_literal_atom("value"),
    ]);
    let map = |base, pairs| {
        Term::Tuple(vec![
            atom_term("c_map"),
            nil(),
            base,
            pairs,
            atom_term("false"),
        ])
    };
    // An unknown pair operator is rejected when decoding, before rendering.
    assert_bad_shape(
        &module_with_body("m", "f", map(c_var_atom("Base"), proper_list(vec![pair]))),
        "c_map_pair.op",
    );
    // A map update with a base needs at least one pair to be spellable.
    let module = from_term(&module_with_body("m", "f", map(c_var_atom("Base"), nil()))).unwrap();
    assert!(matches!(
        render(&module),
        Err(CoreErlangError::BadShape { node: "c_map", .. })
    ));
}

#[test]
fn render_rejects_expressions_in_constant_positions() {
    use erly_syntax::core_erlang::CLiteral;

    let mut module = from_term(&module_with_body("m", "f", c_literal_atom("ok"))).unwrap();
    for value in [
        Term::Map(vec![]),
        Term::Binary(vec![1]),
        Term::Export(erly_etf::Export {
            module: Atom::known("erlang"),
            function: Atom::known("length"),
            arity: 1,
        }),
    ] {
        let nested = Term::Tuple(vec![value]);
        module.attrs = vec![(
            Atom::known("value"),
            Cerl::Literal(CLiteral {
                anno: vec![],
                val: nested.clone(),
            }),
        )];
        assert!(matches!(
            render(&module),
            Err(CoreErlangError::BadShape {
                node: "attribute",
                ..
            })
        ));
        module.attrs.clear();
        module.anno = vec![nested];
        assert!(matches!(
            render(&module),
            Err(CoreErlangError::BadShape {
                node: "annotation",
                ..
            })
        ));
        module.anno.clear();
    }
}

// ---------------------------------------------------------------------------
// Error-variant tests (four variants reachable at v0.1)
// ---------------------------------------------------------------------------

#[test]
fn error_not_core_module_wrong_tag() {
    let term = Term::Tuple(vec![atom_term("c_fun")]);
    assert_eq!(from_term(&term), Err(CoreErlangError::NotCoreModule));
}

#[test]
fn error_not_core_module_wrong_arity() {
    let term = Term::Tuple(vec![atom_term("c_module"), nil()]);
    assert_eq!(from_term(&term), Err(CoreErlangError::NotCoreModule));
}

#[test]
fn error_not_core_module_not_tuple() {
    let term = atom_term("not_a_module");
    assert_eq!(from_term(&term), Err(CoreErlangError::NotCoreModule));
}

#[test]
fn error_not_literal_atom_wrong_name_type() {
    // Module name slot is a c_literal carrying an integer, not an atom.
    let name = Term::Tuple(vec![atom_term("c_literal"), nil(), Term::SmallInteger(42)]);
    let term = Term::Tuple(vec![
        atom_term("c_module"),
        nil(),
        name,
        nil(), // exports
        nil(), // attrs
        nil(), // defs
    ]);
    let err = from_term(&term).expect_err("a non-atom module name must be rejected");
    assert_eq!(
        err,
        CoreErlangError::NotLiteralAtom {
            got: erly_etf::TermDescription::Integer(42),
        }
    );
    assert!(
        err.to_string().contains("integer 42"),
        "the diagnostic must name the rejected integer, got: {err}"
    );
}

#[test]
fn error_bad_shape_wrong_apply_arity() {
    // c_apply tuple with only 2 elements (tag + anno), missing op and args.
    let bad_apply = Term::Tuple(vec![atom_term("c_apply"), nil()]);
    let term = module_with_body("m", "f", bad_apply);
    let err = from_term(&term);
    assert!(
        matches!(
            err,
            Err(CoreErlangError::BadShape {
                node: "c_apply",
                ..
            })
        ),
        "got: {err:?}"
    );
}

#[test]
fn error_not_boolean_is_pat() {
    // c_map with is_pat = some_atom (not true/false).
    let c_map = Term::Tuple(vec![
        atom_term("c_map"),
        nil(),
        Term::Tuple(vec![atom_term("c_literal"), nil(), Term::Map(vec![])]),
        nil(),              // es = []
        atom_term("maybe"), // not a boolean
    ]);
    let term = module_with_body("m", "f", c_map);
    let err = from_term(&term);
    assert!(
        matches!(err, Err(CoreErlangError::NotBoolean { field: "is_pat" })),
        "got: {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Happy-path: decode a minimal module
// ---------------------------------------------------------------------------

#[test]
fn from_term_minimal_module() {
    // fun () -> ok
    let body = c_fun_0(c_literal_atom("ok"));
    let term = Term::Tuple(vec![
        atom_term("c_module"),
        nil(),
        c_literal_atom("test_module"),
        proper_list(vec![export_c_var("f", 0)]),
        nil(),
        proper_list(vec![def_pair("f", 0, body)]),
    ]);
    let module = from_term(&term).expect("minimal module should decode");
    assert_eq!(module.name.as_str(), "test_module");
    assert_eq!(module.exports.len(), 1);
    assert_eq!(module.exports[0].name.as_str(), "f");
    assert_eq!(module.exports[0].arity, 0);
    assert_eq!(module.defs.len(), 1);
    assert_eq!(module.defs[0].0.name.as_str(), "f");
}

#[test]
fn from_term_c_apply_in_def() {
    // fun () -> apply f/0 ()
    let apply = Term::Tuple(vec![
        atom_term("c_apply"),
        nil(),
        c_var_fname("f", 0),
        nil(), // empty args list
    ]);
    let term = module_with_body("m", "f", apply);
    let module = from_term(&term).expect("c_apply module should decode");
    let Cerl::Fun(fun) = &module.defs[0].1 else {
        panic!("def value must be a c_fun, got {:?}", module.defs[0].1);
    };
    assert!(matches!(fun.body.as_ref(), Cerl::Apply(_)));
}

#[test]
fn from_term_c_call_in_def() {
    // fun () -> call erlang:'+'(1, 2)
    let call = Term::Tuple(vec![
        atom_term("c_call"),
        nil(),
        c_literal_atom("erlang"),
        c_literal_atom("+"),
        proper_list(vec![
            Term::Tuple(vec![atom_term("c_literal"), nil(), Term::SmallInteger(1)]),
            Term::Tuple(vec![atom_term("c_literal"), nil(), Term::SmallInteger(2)]),
        ]),
    ]);
    let term = module_with_body("m", "f", call);
    let module = from_term(&term).expect("c_call module should decode");
    let Cerl::Fun(fun) = &module.defs[0].1 else {
        panic!("def value must be a c_fun, got {:?}", module.defs[0].1);
    };
    assert!(matches!(fun.body.as_ref(), Cerl::Call(_)));
}

#[test]
fn from_term_c_case_in_def() {
    let clause = Term::Tuple(vec![
        atom_term("c_clause"),
        nil(),
        proper_list(vec![c_var_atom("X")]),
        c_literal_atom("true"),
        c_literal_atom("ok"),
    ]);
    let case = Term::Tuple(vec![
        atom_term("c_case"),
        nil(),
        c_var_atom("X"),
        proper_list(vec![clause]),
    ]);
    let fun = Term::Tuple(vec![
        atom_term("c_fun"),
        nil(),
        proper_list(vec![c_var_atom("X")]),
        case,
    ]);
    let term = Term::Tuple(vec![
        atom_term("c_module"),
        nil(),
        c_literal_atom("m"),
        proper_list(vec![export_c_var("f", 1)]),
        nil(),
        proper_list(vec![def_pair("f", 1, fun)]),
    ]);
    let module = from_term(&term).expect("c_case module should decode");
    let Cerl::Fun(outer) = &module.defs[0].1 else {
        panic!("def value must be a c_fun, got {:?}", module.defs[0].1);
    };
    assert!(matches!(outer.body.as_ref(), Cerl::Case(_)));
}

#[test]
fn from_term_c_map_is_pat_false() {
    let pair = Term::Tuple(vec![
        atom_term("c_map_pair"),
        nil(),
        c_literal_atom("assoc"),
        c_literal_atom("key"),
        c_literal_atom("val"),
    ]);
    let c_map = Term::Tuple(vec![
        atom_term("c_map"),
        nil(),
        Term::Tuple(vec![atom_term("c_literal"), nil(), Term::Map(vec![])]),
        proper_list(vec![pair]),
        atom_term("false"),
    ]);
    let term = module_with_body("m", "f", c_map);
    let module = from_term(&term).expect("c_map module should decode");
    let Cerl::Fun(fun) = &module.defs[0].1 else {
        panic!("def value must be a c_fun, got {:?}", module.defs[0].1);
    };
    let Cerl::Map(m) = fun.body.as_ref() else {
        panic!("def body must be a c_map, got {:?}", fun.body.as_ref());
    };
    assert!(!m.is_pat);
}

#[test]
fn from_term_c_binary_empty_in_def() {
    let binary = Term::Tuple(vec![
        atom_term("c_binary"),
        nil(),
        nil(), // empty segments list
    ]);
    let term = module_with_body("m", "f", binary);
    let module = from_term(&term).expect("c_binary module should decode");
    let Cerl::Fun(fun) = &module.defs[0].1 else {
        panic!("def value must be a c_fun, got {:?}", module.defs[0].1);
    };
    assert!(matches!(fun.body.as_ref(), Cerl::Binary(_)));
}

#[test]
fn from_term_c_try_in_def() {
    let try_node = Term::Tuple(vec![
        atom_term("c_try"),
        nil(),
        c_literal_atom("might_fail"),
        proper_list(vec![c_var_atom("X")]),
        c_var_atom("X"),
        proper_list(vec![
            c_var_atom("Class"),
            c_var_atom("Reason"),
            c_var_atom("Stack"),
        ]),
        c_literal_atom("error"),
    ]);
    let term = module_with_body("m", "f", try_node);
    let module = from_term(&term).expect("c_try module should decode");
    let Cerl::Fun(fun) = &module.defs[0].1 else {
        panic!("def value must be a c_fun, got {:?}", module.defs[0].1);
    };
    assert!(matches!(fun.body.as_ref(), Cerl::Try(_)));
}

#[test]
fn from_term_c_receive_in_def() {
    let clause = Term::Tuple(vec![
        atom_term("c_clause"),
        nil(),
        proper_list(vec![c_var_atom("Msg")]),
        c_literal_atom("true"),
        c_var_atom("Msg"),
    ]);
    let receive = Term::Tuple(vec![
        atom_term("c_receive"),
        nil(),
        proper_list(vec![clause]),
        c_literal_atom("infinity"),
        c_literal_atom("ok"),
    ]);
    let term = module_with_body("m", "f", receive);
    let module = from_term(&term).expect("c_receive module should decode");
    let Cerl::Fun(fun) = &module.defs[0].1 else {
        panic!("def value must be a c_fun, got {:?}", module.defs[0].1);
    };
    assert!(matches!(fun.body.as_ref(), Cerl::Receive(_)));
}

// ---------------------------------------------------------------------------
// BLOCKER 1: render handles large integers (>128-bit BigInt must not panic)
// ---------------------------------------------------------------------------

#[test]
fn render_handles_large_integers() {
    // Construct a BigInt larger than 128 bits (17 bytes = 136 bits).
    // Value: 0x01_0000_0000_0000_0000_0000_0000_0000_0000 (2^128 exactly).
    // Little-endian: [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1].
    let digits: Vec<u8> = {
        let mut d = vec![0u8; 16];
        d.push(1); // the 2^128 byte (index 16 = most-significant)
        d
    };
    let big = erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits,
    };
    // Expected decimal: 2^128 = 340282366920938463463374607431768211456
    let expected_decimal = "340282366920938463463374607431768211456";

    // Build a module carrying this BigInt as a c_literal.
    let literal = Term::Tuple(vec![atom_term("c_literal"), nil(), Term::BigInt(big)]);
    let term = module_with_body("m", "f", literal);
    let module = from_term(&term).expect("module with BigInt literal should decode");

    // render must not panic and must produce the correct decimal string.
    let output = render(&module).unwrap();
    assert!(
        output.contains(expected_decimal),
        "render output does not contain expected decimal {expected_decimal}; got: {output}"
    );

    // Also check a negative large integer.
    let digits_neg: Vec<u8> = {
        let mut d = vec![0u8; 16];
        d.push(1);
        d
    };
    let big_neg = erly_etf::BigInt {
        sign: erly_etf::Sign::Negative,
        digits: digits_neg,
    };
    let literal_neg = Term::Tuple(vec![atom_term("c_literal"), nil(), Term::BigInt(big_neg)]);
    let term_neg = module_with_body("m", "g", literal_neg);
    let module_neg = from_term(&term_neg).expect("module with negative BigInt should decode");
    let output_neg = render(&module_neg).unwrap();
    let expected_neg = format!("-{expected_decimal}");
    assert!(
        output_neg.contains(&expected_neg),
        "render output does not contain expected negative decimal {expected_neg}; got: {output_neg}"
    );
}

// ---------------------------------------------------------------------------
// BLOCKER 2: c_record / c_record_pair / c_opaque coverage
// ---------------------------------------------------------------------------

/// c_record: {c_record, Anno, Arg, Id, Es} -- 5-tuple.
/// Wraps a c_record inside a minimal c_module so from_term exercises the full path.
#[test]
fn from_term_c_record_in_def() {
    // id = c_literal('my_record') -- just an atom literal as the record id.
    let id = c_literal_atom("my_record");
    // arg = c_literal('ok') -- placeholder arg (new/empty record context).
    let arg = c_literal_atom("ok");
    // es = [c_record_pair(c_literal('field1'), c_literal('value1'))]
    let rp = Term::Tuple(vec![
        atom_term("c_record_pair"),
        nil(),
        c_literal_atom("field1"),
        c_literal_atom("value1"),
    ]);
    let c_record = Term::Tuple(vec![
        atom_term("c_record"),
        nil(),
        arg,
        id,
        proper_list(vec![rp]),
    ]);
    let term = module_with_body("m", "f", c_record);
    let module = from_term(&term).expect("c_record module should decode");
    let Cerl::Fun(fun) = &module.defs[0].1 else {
        panic!("def value must be a c_fun, got {:?}", module.defs[0].1);
    };
    let Cerl::Record(rec) = fun.body.as_ref() else {
        panic!("expected Cerl::Record in fun body, got: {:?}", fun.body);
    };
    assert_eq!(rec.es.len(), 1, "expected one c_record_pair in es");
    assert!(
        matches!(rec.es[0], Cerl::RecordPair(_)),
        "expected Cerl::RecordPair as the es element"
    );
}

/// c_record_pair: {c_record_pair, Anno, Key, Val} -- 4-tuple.
#[test]
fn from_term_c_record_pair_in_def() {
    let rp = Term::Tuple(vec![
        atom_term("c_record_pair"),
        nil(),
        c_literal_atom("field_key"),
        c_literal_atom("field_val"),
    ]);
    // Wrap inside a c_record so from_term decodes the pair through decode_cerl_list.
    let id = c_literal_atom("rec");
    let arg = c_literal_atom("ok");
    let c_record = Term::Tuple(vec![
        atom_term("c_record"),
        nil(),
        arg,
        id,
        proper_list(vec![rp]),
    ]);
    let term = module_with_body("m", "f", c_record);
    let module = from_term(&term).expect("c_record_pair inside c_record should decode");
    let Cerl::Fun(fun) = &module.defs[0].1 else {
        panic!("def value must be a c_fun, got {:?}", module.defs[0].1);
    };
    let Cerl::Record(rec) = fun.body.as_ref() else {
        panic!("expected Cerl::Record in fun body, got: {:?}", fun.body);
    };
    let pair = &rec.es[0];
    let Cerl::RecordPair(rp_node) = pair else {
        panic!("expected Cerl::RecordPair as the es element, got {pair:?}");
    };
    // The retained key and value must be the exact literals that went in.
    let Cerl::Literal(key_lit) = rp_node.key.as_ref() else {
        panic!("expected key to be Cerl::Literal");
    };
    let Cerl::Literal(val_lit) = rp_node.val.as_ref() else {
        panic!("expected val to be Cerl::Literal");
    };
    assert_eq!(
        key_lit.val,
        Term::Atom(Atom::known("field_key")),
        "record pair key must round-trip"
    );
    assert_eq!(
        val_lit.val,
        Term::Atom(Atom::known("field_val")),
        "record pair value must round-trip"
    );
}

/// c_opaque: {c_opaque, Anno, Val} -- 3-tuple.
/// Val is an arbitrary term (Dialyzer type annotation); carried opaquely.
#[test]
fn from_term_c_opaque_in_def() {
    // Val is an arbitrary term -- use a small tuple as a stand-in for a type annotation.
    let opaque_val = Term::Tuple(vec![atom_term("t_atom"), nil()]);
    let c_opaque = Term::Tuple(vec![atom_term("c_opaque"), nil(), opaque_val.clone()]);
    let term = module_with_body("m", "f", c_opaque);
    let module = from_term(&term).expect("c_opaque module should decode");
    let Cerl::Fun(fun) = &module.defs[0].1 else {
        panic!("def value must be a c_fun, got {:?}", module.defs[0].1);
    };
    {
        assert!(
            matches!(fun.body.as_ref(), Cerl::Opaque(_)),
            "expected Cerl::Opaque in fun body, got: {:?}",
            fun.body
        );
        if let Cerl::Opaque(op) = fun.body.as_ref() {
            assert_eq!(
                op.val, opaque_val,
                "c_opaque val should be carried verbatim"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Remaining happy-path tests
// ---------------------------------------------------------------------------

#[test]
fn from_term_c_var_bigint_name_decodes() {
    // cerl.erl's `var_name() :: integer() | atom() | {atom(), integer()}` --
    // Erlang's `integer()` is unbounded, so a compiler-generated id past
    // i64 is canonical, not a malformed shape. Decode it into the
    // `VarName::BigInt` variant rather than rejecting with `BadShape`.
    use erly_syntax::core_erlang::{Cerl, VarName};

    // 2^128 (17 little-endian bytes, MSB = 1).
    let mut digits = vec![0u8; 16];
    digits.push(1);
    let big = erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits,
    };
    let c_var = Term::Tuple(vec![atom_term("c_var"), nil(), Term::BigInt(big)]);
    let term = module_with_body("m", "f", c_var);
    let module = from_term(&term).expect("c_var with BigInt name should decode");

    // Drill into the def body and assert the variant.
    let def_body = &module.defs[0].1;
    let Cerl::Fun(cfun) = def_body else {
        panic!("expected Cerl::Fun, got {:?}", def_body);
    };
    let Cerl::Var(cvar) = cfun.body.as_ref() else {
        panic!("expected Cerl::Var");
    };
    assert!(
        matches!(cvar.name, VarName::BigInt(_)),
        "expected VarName::BigInt, got {:?}",
        cvar.name
    );

    // Render must produce the canonical decimal underscore form.
    let output = render(&module).unwrap();
    assert!(
        output.contains("_340282366920938463463374607431768211456"),
        "render output should contain the BigInt decimal; got: {output}"
    );
}

#[test]
fn from_term_module_with_attrs() {
    let attr_key = c_literal_atom("vsn");
    let attr_val = c_literal_atom("1_0_0");
    let attrs = proper_list(vec![Term::Tuple(vec![attr_key, attr_val])]);
    let body = c_fun_0(c_literal_atom("ok"));
    let term = Term::Tuple(vec![
        atom_term("c_module"),
        nil(),
        c_literal_atom("mymod"),
        proper_list(vec![export_c_var("f", 0)]),
        attrs,
        proper_list(vec![def_pair("f", 0, body)]),
    ]);
    let module = from_term(&term).expect("module with attrs should decode");
    assert_eq!(module.name.as_str(), "mymod");
    assert_eq!(module.attrs.len(), 1);
    assert_eq!(module.attrs[0].0.as_str(), "vsn");
    // The decoded attribute value must be the literal that went in.
    let Cerl::Literal(val) = &module.attrs[0].1 else {
        panic!("attribute value must be a c_literal");
    };
    assert_eq!(
        val.val,
        Term::Atom(Atom::known("1_0_0")),
        "attribute value must round-trip"
    );
}

// ---------------------------------------------------------------------------
// term_to_u32 out-of-range rejection
// ---------------------------------------------------------------------------

#[test]
fn error_bad_shape_arity_negative_integer() {
    // A c_var carrying {Name, Arity} where Arity is a negative Term::Integer.
    // Before the fix, `*n as u32` on a negative i32 would silently wrap to a
    // large nonsense arity.  After the fix, `u32::try_from(*n).ok()` returns
    // None for any negative value and the parser surfaces BadShape.
    let c_var = Term::Tuple(vec![
        atom_term("c_var"),
        nil(),
        Term::Tuple(vec![atom_term("bad_fn"), Term::Integer(-1)]),
    ]);
    let term = module_with_body("m", "f", c_var);
    let err = from_term(&term);
    assert!(
        matches!(
            err,
            Err(CoreErlangError::BadShape {
                node: "c_fname",
                ..
            })
        ),
        "expected BadShape for negative arity; got: {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Clean-mode annotation stripping
// ---------------------------------------------------------------------------

/// A node carrying only a line-number annotation renders WITHOUT the
/// `(node -| Anno)` wrapper in clean mode (matching core_pp.erl strip_line/1).
#[test]
fn anno_line_only_no_wrapper() {
    // Build a module whose single def body is a c_literal 'ok' with a line
    // annotation: Anno = [42]  (integer = line number).
    let lit_with_line_anno = Term::Tuple(vec![
        atom_term("c_literal"),
        Term::List {
            elements: vec![Term::SmallInteger(42)],
            tail: Box::new(nil()),
        },
        atom_term("ok"),
    ]);
    let term = module_with_body("m", "f", lit_with_line_anno);
    let module = from_term(&term).expect("module with line-anno literal should decode");
    let output = render(&module).unwrap();
    // The literal 'ok' should appear without a `(ok -| [...])` wrapper.
    assert!(
        output.contains("ok"),
        "expected 'ok' in output; got: {output}"
    );
    assert!(
        !output.contains("-|"),
        "line-only anno should be stripped; no `-|` expected; got: {output}"
    );
}

/// A node carrying a line annotation AND another (non-line) annotation renders
/// WITH the wrapper, but with the line entry stripped from the displayed Anno.
#[test]
fn anno_line_plus_other_keeps_wrapper_strips_line() {
    // Anno = [42, foo]  -- line 42 + atom foo (non-line entry).
    let lit_with_mixed_anno = Term::Tuple(vec![
        atom_term("c_literal"),
        Term::List {
            elements: vec![Term::SmallInteger(42), atom_term("foo")],
            tail: Box::new(nil()),
        },
        atom_term("ok"),
    ]);
    let term = module_with_body("m", "f", lit_with_mixed_anno);
    let module = from_term(&term).expect("module with mixed anno should decode");
    let output = render(&module).unwrap();
    // The wrapper must appear because 'foo' survives stripping.
    assert!(
        output.contains("-|"),
        "mixed anno should produce a wrapper; got: {output}"
    );
    // The atom 'foo' should appear in the rendered anno.
    assert!(
        output.contains("foo"),
        "non-line anno entry 'foo' should appear; got: {output}"
    );
    // The integer 42 should NOT appear in the annotation section.
    let anno_section = output.split("-|").nth(1).unwrap_or("");
    assert!(
        !anno_section.contains("42"),
        "line number 42 should be stripped from displayed anno; got anno section: {anno_section}"
    );
}

// ---------------------------------------------------------------------------
// Binary flag tail rendering
// ---------------------------------------------------------------------------

/// Binary literals render binary-segment flags as ['unsigned'|['big']] (no
/// extra |[] tail), matching OTP's core_pp.erl cons-chain rendering.
#[test]
fn binary_flag_tail_no_extra_nil() {
    // Build a module with a c_literal carrying a two-byte binary.
    let lit = Term::Tuple(vec![
        atom_term("c_literal"),
        nil(),
        Term::Binary(vec![0x41, 0x42]),
    ]);
    let term = module_with_body("m", "f", lit);
    let module = from_term(&term).expect("binary literal module should decode");
    let output = render(&module).unwrap();
    // Must contain the correct flag tail.
    assert!(
        output.contains("['unsigned'|['big']]"),
        "expected ['unsigned'|['big']] in output; got: {output}"
    );
    // Must NOT contain the old form with the spurious |[].
    assert!(
        !output.contains("['unsigned'|['big'|[]]]"),
        "unexpected old form ['unsigned'|['big'|[]]] in output; got: {output}"
    );
}

// ---------------------------------------------------------------------------
// Atom-quoting escape sequences
// ---------------------------------------------------------------------------

/// Atoms containing \b (0x08 backspace) render as 'foo\\bbar'.
#[test]
fn atom_quoting_backspace_escape() {
    let a = erly_symbols::Atom::from_latin1(b"foo\x08bar").expect("valid latin1");
    let lit = Term::Tuple(vec![atom_term("c_literal"), nil(), Term::Atom(a)]);
    let term = module_with_body("m", "f", lit);
    let module = from_term(&term).expect("module with backspace atom should decode");
    let output = render(&module).unwrap();
    // The atom should be rendered with \\b escape sequence.
    assert!(
        output.contains(r"'foo\bbar'"),
        r"expected 'foo\bbar' in output; got: {output}"
    );
}

/// Atoms containing 0x01 (SOH, unnamed control) render with octal escape.
#[test]
fn atom_quoting_unnamed_control_octal() {
    let a = erly_symbols::Atom::from_latin1(b"\x01").expect("valid latin1");
    let lit = Term::Tuple(vec![atom_term("c_literal"), nil(), Term::Atom(a)]);
    let term = module_with_body("m", "f", lit);
    let module = from_term(&term).expect("module with control atom should decode");
    let output = render(&module).unwrap();
    // 0x01 octal is \001.
    assert!(
        output.contains(r"'\001'"),
        r"expected '\001' octal escape in output; got: {output}"
    );
}

// ---------------------------------------------------------------------------
// Render branch coverage (audit drift fix)
// ---------------------------------------------------------------------------

/// format_module annotation wrapper: a Module with a non-empty anno field must
/// produce the `( module ... -| [...] )` wrapper rather than the bare inner form.
#[test]
fn render_format_module_anno_wrapper() {
    use erly_symbols::Atom;
    use erly_syntax::core_erlang::Module;

    let module = Module {
        anno: vec![atom_term("generated")],
        name: Atom::known("mymod"),
        exports: vec![],
        attrs: vec![],
        defs: vec![],
    };
    let output = render(&module).unwrap();
    // Wrapped form must start with `(` and contain the annotation separator.
    assert!(
        output.starts_with("( "),
        "annotated module must start with '( '; got: {output}"
    );
    assert!(
        output.contains("-| "),
        "annotated module must contain '-| '; got: {output}"
    );
    assert!(
        output.contains("generated"),
        "anno atom must appear after '-| '; got: {output}"
    );
}

/// format_record_id fallback: a CRecord whose id is a c_literal carrying a
/// Tuple whose elements are not both atoms (e.g., {atom, integer}) must fall
/// through to the `format_cerl(id, ...)` fallback path, producing some output.
#[test]
fn render_format_record_id_fallback() {
    use erly_symbols::Atom;
    use erly_syntax::core_erlang::{CFun, CLiteral, CRecord, FunctionName, Module};

    // id = c_literal({some_tag, 99}) -- Tuple(Atom, Integer).
    // Does NOT match {Atom, Atom} (two-atom cross-module shape), Nil, or bare Atom.
    let id_val = Term::Tuple(vec![atom_term("some_tag"), Term::Integer(99)]);
    let id_cerl = erly_syntax::core_erlang::Cerl::Literal(CLiteral {
        anno: vec![],
        val: id_val,
    });
    let node = erly_syntax::core_erlang::Cerl::Record(CRecord {
        anno: vec![],
        arg: Box::new(erly_syntax::core_erlang::Cerl::Literal(CLiteral {
            anno: vec![],
            val: atom_term("ok"),
        })),
        id: Box::new(id_cerl),
        es: vec![],
    });
    // Build the module directly using public types.
    let def_body = erly_syntax::core_erlang::Cerl::Fun(CFun {
        anno: vec![],
        vars: vec![],
        body: Box::new(node),
    });
    let module = Module {
        anno: vec![],
        name: Atom::known("m"),
        exports: vec![],
        attrs: vec![],
        defs: vec![(
            FunctionName {
                name: Atom::known("f"),
                arity: 0,
            },
            def_body,
        )],
    };
    let output = render(&module).unwrap();
    // The fallback path renders the id via format_cerl, so the record
    // keeps the full literal id tuple: `~#` + `{some_tag,99}` + the empty
    // field list.
    assert!(
        !output.is_empty(),
        "record with non-standard id must render non-empty"
    );
    assert!(
        output.contains("~#{'some_tag',99}{}"),
        "fallback record id rendering must keep the id literal tuple; got: {output}"
    );
}

#[test]
fn render_module_annotation_tuple_constant() {
    use erly_symbols::Atom;
    use erly_syntax::core_erlang::Module;

    // Tuple constants use the ordinary literal spelling in annotations.
    let module = Module {
        anno: vec![Term::Tuple(vec![atom_term("user_tag"), atom_term("info")])],
        name: Atom::known("m"),
        exports: vec![],
        attrs: vec![],
        defs: vec![],
    };
    let output = render(&module).unwrap();
    assert!(output.contains("-| [{'user_tag','info'}]"), "{output}");
}

#[test]
fn render_module_annotation_list_constant() {
    use erly_symbols::Atom;
    use erly_syntax::core_erlang::Module;

    // The annotation list contains a list constant with one quoted atom.
    let list_item = Term::List {
        elements: vec![atom_term("tag")],
        tail: Box::new(Term::Nil),
    };
    let module = Module {
        anno: vec![list_item],
        name: Atom::known("m"),
        exports: vec![],
        attrs: vec![],
        defs: vec![],
    };
    let output = render(&module).unwrap();
    assert!(output.contains("-| [['tag']]"), "{output}");
}

/// format_list_tail non-empty-cons-with-anno: when the tail of a cons is
/// itself a Cerl::Cons carrying a non-empty annotation, the rendering must
/// use `|` (pipe) rather than `,` to separate the tail, because the
/// `cons.anno.is_empty()` guard fails.
#[test]
fn render_format_list_tail_cons_with_anno_uses_pipe() {
    use erly_symbols::Atom;
    use erly_syntax::core_erlang::{CCons, CFun, CLiteral, FunctionName, Module};

    // Build: [1 | TailCons] where TailCons has a non-empty anno.
    // TailCons = (Cerl::Cons with anno=[foo]) { hd=2, tl=[] }
    let inner_nil = erly_syntax::core_erlang::Cerl::Literal(CLiteral {
        anno: vec![],
        val: Term::Nil,
    });
    // The tail cons carries a non-empty annotation -- this causes the
    // `cons.anno.is_empty()` guard to fail, routing to the `|Tail]` fallback.
    let tail_cons = erly_syntax::core_erlang::Cerl::Cons(CCons {
        anno: vec![atom_term("anno")],
        hd: Box::new(erly_syntax::core_erlang::Cerl::Literal(CLiteral {
            anno: vec![],
            val: Term::Integer(2),
        })),
        tl: Box::new(inner_nil),
    });
    let outer_cons = erly_syntax::core_erlang::Cerl::Cons(CCons {
        anno: vec![],
        hd: Box::new(erly_syntax::core_erlang::Cerl::Literal(CLiteral {
            anno: vec![],
            val: Term::Integer(1),
        })),
        tl: Box::new(tail_cons),
    });

    let def_body = erly_syntax::core_erlang::Cerl::Fun(CFun {
        anno: vec![],
        vars: vec![],
        body: Box::new(outer_cons),
    });
    let module = Module {
        anno: vec![],
        name: Atom::known("m"),
        exports: vec![],
        attrs: vec![],
        defs: vec![(
            FunctionName {
                name: Atom::known("f"),
                arity: 0,
            },
            def_body,
        )],
    };
    let output = render(&module).unwrap();
    // The tail cons has a non-empty anno, so format_list_tail falls to the
    // `|Tail]` branch: output must contain `|`.
    assert!(
        output.contains('|'),
        "cons tail with anno must render with pipe separator; got: {output}"
    );
    // Must NOT render as a plain comma-separated list (the comma path requires
    // anno to be empty).
    assert!(
        !output.contains("[1,2]"),
        "cons tail with anno must not use comma form; got: {output}"
    );
}

// ---------------------------------------------------------------------------
// c_record.id and c_record_pair.key must be c_literal
// ---------------------------------------------------------------------------

/// Decoding a c_record whose id slot is a c_var (not c_literal) must fail
/// with BadShape for "c_record.id".
#[test]
fn c_record_non_literal_id_rejected() {
    // id = c_var('X') -- wrong; core_parse.hrl:88-89 requires c_literal.
    let bad_id = c_var_atom("X");
    let arg = c_literal_atom("ok");
    let c_record = Term::Tuple(vec![
        atom_term("c_record"),
        nil(),
        arg,
        bad_id,
        nil(), // es = []
    ]);
    let term = module_with_body("m", "f", c_record);
    let err = from_term(&term);
    assert!(
        matches!(
            err,
            Err(CoreErlangError::BadShape {
                node: "c_record.id",
                ..
            })
        ),
        "expected BadShape for non-literal c_record.id; got: {err:?}"
    );
}

/// Decoding a c_record_pair whose key slot is a c_var (not c_literal) must
/// fail with BadShape for "c_record_pair.key".
#[test]
fn c_record_pair_non_literal_key_rejected() {
    // key = c_var('X') -- wrong; core_parse.hrl:92-94 requires c_literal.
    let bad_key = c_var_atom("X");
    let rp = Term::Tuple(vec![
        atom_term("c_record_pair"),
        nil(),
        bad_key,
        c_literal_atom("value"),
    ]);
    // Wrap inside a c_record with a valid id so decoding reaches the pair.
    let c_record = Term::Tuple(vec![
        atom_term("c_record"),
        nil(),
        c_literal_atom("ok"),
        c_literal_atom("my_rec"),
        Term::List {
            elements: vec![rp],
            tail: Box::new(nil()),
        },
    ]);
    let term = module_with_body("m", "f", c_record);
    let err = from_term(&term);
    assert!(
        matches!(
            err,
            Err(CoreErlangError::BadShape {
                node: "c_record_pair.key",
                ..
            })
        ),
        "expected BadShape for non-literal c_record_pair.key; got: {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Fields typed as one record kind reject every other kind
// ---------------------------------------------------------------------------

fn module_with(attrs: Vec<Term>, defs: Vec<Term>) -> Term {
    Term::Tuple(vec![
        atom_term("c_module"),
        nil(),
        c_literal_atom("m"),
        nil(),
        proper_list(attrs),
        proper_list(defs),
    ])
}

fn c_clause(body: Term) -> Term {
    Term::Tuple(vec![
        atom_term("c_clause"),
        nil(),
        proper_list(vec![c_var_atom("X")]),
        c_literal_atom("true"),
        body,
    ])
}

fn assert_bad_shape(term: &Term, node: &str) {
    match from_term(term) {
        Err(CoreErlangError::BadShape { node: got, .. }) if got == node => {}
        other => panic!("expected BadShape at {node}, got {other:?}"),
    }
}

#[test]
fn attribute_value_must_be_a_literal() {
    let attr = Term::Tuple(vec![c_literal_atom("vsn"), c_var_atom("X")]);
    assert_bad_shape(&module_with(vec![attr], vec![]), "c_module.attrs value");
}

#[test]
fn definition_value_must_be_a_fun() {
    let def = def_pair("f", 0, c_literal_atom("ok"));
    assert_bad_shape(&module_with(vec![], vec![def]), "c_module.defs value");
}

fn letrec(name: Term, value: Term) -> Term {
    Term::Tuple(vec![
        atom_term("c_letrec"),
        nil(),
        proper_list(vec![Term::Tuple(vec![name, value])]),
        c_literal_atom("ok"),
    ])
}

#[test]
fn letrec_definitions_need_a_function_name_and_a_fun() {
    let ok = letrec(c_var_fname("g", 0), c_fun_0(c_literal_atom("ok")));
    assert!(from_term(&module_with_body("m", "f", ok)).is_ok());

    let plain_var = letrec(c_var_atom("G"), c_fun_0(c_literal_atom("ok")));
    assert_bad_shape(&module_with_body("m", "f", plain_var), "c_letrec.defs name");

    let not_fun = letrec(c_var_fname("g", 0), c_literal_atom("ok"));
    assert_bad_shape(&module_with_body("m", "f", not_fun), "c_letrec.defs value");
}

#[test]
fn case_and_receive_clauses_must_be_clause_nodes() {
    let case = |clause| {
        Term::Tuple(vec![
            atom_term("c_case"),
            nil(),
            c_literal_atom("x"),
            proper_list(vec![clause]),
        ])
    };
    let good = case(c_clause(c_literal_atom("ok")));
    assert!(from_term(&module_with_body("m", "f", good)).is_ok());
    let bad = case(c_literal_atom("ok"));
    assert_bad_shape(&module_with_body("m", "f", bad), "c_case.clauses");

    let receive = Term::Tuple(vec![
        atom_term("c_receive"),
        nil(),
        proper_list(vec![c_literal_atom("ok")]),
        c_literal_atom("infinity"),
        c_literal_atom("true"),
    ]);
    assert_bad_shape(&module_with_body("m", "f", receive), "c_receive.clauses");
}

// ---------------------------------------------------------------------------
// Annotations
// ---------------------------------------------------------------------------

#[test]
fn name_wrapper_annotations_are_checked() {
    let bad_name = Term::Tuple(vec![
        atom_term("c_literal"),
        atom_term("not_a_list"),
        atom_term("m"),
    ]);
    let module = Term::Tuple(vec![
        atom_term("c_module"),
        nil(),
        bad_name,
        nil(),
        nil(),
        nil(),
    ]);
    assert_bad_shape(&module, "c_literal");

    let bad_fname = Term::Tuple(vec![
        atom_term("c_var"),
        atom_term("not_a_list"),
        Term::Tuple(vec![atom_term("f"), Term::SmallInteger(0)]),
    ]);
    let def = Term::Tuple(vec![bad_fname, c_fun_0(c_literal_atom("ok"))]);
    assert_bad_shape(&module_with(vec![], vec![def]), "c_var(fname)");
}

#[test]
fn annotation_errors_name_the_enclosing_node() {
    let tuple = Term::Tuple(vec![atom_term("c_tuple"), atom_term("not_a_list"), nil()]);
    assert_bad_shape(&module_with_body("m", "f", tuple), "c_tuple");
}

// ---------------------------------------------------------------------------
// Nesting bound
// ---------------------------------------------------------------------------

/// Wrap `inner` in one level of `shape`.
fn core_wrap(shape: &str, inner: Term) -> Term {
    match shape {
        "c_cons" => Term::Tuple(vec![atom_term("c_cons"), nil(), c_literal_atom("x"), inner]),
        "c_case" => Term::Tuple(vec![
            atom_term("c_case"),
            nil(),
            c_literal_atom("x"),
            proper_list(vec![c_clause(inner)]),
        ]),
        "c_fun" => c_fun_0(inner),
        "c_let" => Term::Tuple(vec![
            atom_term("c_let"),
            nil(),
            proper_list(vec![c_var_atom("X")]),
            c_literal_atom("x"),
            inner,
        ]),
        "c_try" => Term::Tuple(vec![
            atom_term("c_try"),
            nil(),
            inner,
            proper_list(vec![c_var_atom("X")]),
            c_var_atom("X"),
            proper_list(vec![c_var_atom("C"), c_var_atom("R"), c_var_atom("S")]),
            c_literal_atom("error"),
        ]),
        other => panic!("unknown shape {other}"),
    }
}

/// Cerl nodes one `core_wrap` level adds on the path to its innermost node.
fn core_levels(shape: &str) -> usize {
    if shape == "c_case" { 2 } else { 1 }
}

/// A definition whose `fun` body wraps a literal in `wraps` levels of
/// `shape`: `2 + wraps * core_levels(shape)` cerl nodes deep.
fn module_nesting(shape: &str, wraps: usize) -> Term {
    let mut node = c_literal_atom("end");
    for _ in 0..wraps {
        node = core_wrap(shape, node);
    }
    module_with_body("m", "f", node)
}

#[test]
fn nesting_up_to_the_limit_decodes_and_past_it_is_an_error() {
    let limit = erly_syntax::MAX_NESTING_DEPTH;
    std::thread::Builder::new()
        .stack_size(erly_syntax::READER_STACK_SIZE)
        .spawn(move || {
            for shape in ["c_cons", "c_case", "c_fun", "c_let", "c_try"] {
                // As deep as fits within the limit, then one wrap more.
                let wraps = (limit - 2) / core_levels(shape);
                let module = from_term(&module_nesting(shape, wraps))
                    .unwrap_or_else(|e| panic!("{shape}: {e}"));
                render(&module).unwrap_or_else(|e| panic!("{shape}: {e}"));
                assert_eq!(
                    from_term(&module_nesting(shape, wraps + 1)),
                    Err(CoreErlangError::NestingTooDeep { limit }),
                    "{shape}"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

// ---------------------------------------------------------------------------
// Structural role enforcement (core_parse.hrl / core_lint.erl)
// ---------------------------------------------------------------------------

fn c_map_with(arg: Term, es: Vec<Term>) -> Term {
    Term::Tuple(vec![
        atom_term("c_map"),
        nil(),
        arg,
        proper_list(es),
        atom_term("false"),
    ])
}

fn map_pair_with_op(op: Term) -> Term {
    Term::Tuple(vec![
        atom_term("c_map_pair"),
        nil(),
        op,
        c_literal_atom("k"),
        c_literal_atom("v"),
    ])
}

fn empty_map_literal() -> Term {
    Term::Tuple(vec![atom_term("c_literal"), nil(), Term::Map(vec![])])
}

fn assert_body_bad_shape(body: Term, expected_node: &str) {
    assert_bad_shape(&module_with_body("m", "f", body), expected_node);
}

#[test]
fn map_base_and_pair_roles_are_enforced() {
    let pair = map_pair_with_op(c_literal_atom("assoc"));
    // A base that is neither a variable nor a literal.
    let call = Term::Tuple(vec![atom_term("c_tuple"), nil(), nil()]);
    assert_body_bad_shape(c_map_with(call, vec![pair.clone()]), "c_map.arg");
    // An entry that is not a c_map_pair.
    assert_body_bad_shape(
        c_map_with(empty_map_literal(), vec![c_literal_atom("x")]),
        "c_map.es",
    );
    // A pair operator other than assoc / exact.
    assert_body_bad_shape(
        c_map_with(
            empty_map_literal(),
            vec![map_pair_with_op(c_literal_atom("other"))],
        ),
        "c_map_pair.op",
    );
    assert_body_bad_shape(
        c_map_with(
            empty_map_literal(),
            vec![map_pair_with_op(c_var_atom("Op"))],
        ),
        "c_map_pair.op",
    );
    // `exact` stays accepted.
    let ok = c_map_with(
        c_var_atom("Base"),
        vec![map_pair_with_op(c_literal_atom("exact"))],
    );
    from_term(&module_with_body("m", "f", ok)).expect("exact pair decodes");
}

#[test]
fn record_base_and_entry_roles_are_enforced() {
    let c_record = |arg: Term, es: Vec<Term>| {
        Term::Tuple(vec![
            atom_term("c_record"),
            nil(),
            arg,
            c_literal_atom("rec"),
            proper_list(es),
        ])
    };
    let tuple_node = Term::Tuple(vec![atom_term("c_tuple"), nil(), nil()]);
    assert_body_bad_shape(c_record(tuple_node, vec![]), "c_record.arg");
    assert_body_bad_shape(
        c_record(c_literal_atom("ok"), vec![c_literal_atom("x")]),
        "c_record.es",
    );
}

#[test]
fn binder_lists_must_hold_variables() {
    let fun = Term::Tuple(vec![
        atom_term("c_fun"),
        nil(),
        proper_list(vec![c_literal_atom("x")]),
        c_literal_atom("ok"),
    ]);
    assert_body_bad_shape(fun, "c_fun.vars");

    let let_node = Term::Tuple(vec![
        atom_term("c_let"),
        nil(),
        proper_list(vec![c_literal_atom("x")]),
        c_literal_atom("a"),
        c_literal_atom("b"),
    ]);
    assert_body_bad_shape(let_node, "c_let.vars");

    let try_with = |vars: Vec<Term>, evars: Vec<Term>| {
        Term::Tuple(vec![
            atom_term("c_try"),
            nil(),
            c_literal_atom("a"),
            proper_list(vars),
            c_var_atom("X"),
            proper_list(evars),
            c_literal_atom("h"),
        ])
    };
    let three = || vec![c_var_atom("C"), c_var_atom("R"), c_var_atom("S")];
    assert_body_bad_shape(try_with(vec![c_literal_atom("x")], three()), "c_try.vars");
    assert_body_bad_shape(
        try_with(vec![c_var_atom("X")], vec![c_literal_atom("x"); 3]),
        "c_try.evars",
    );
    assert_body_bad_shape(
        try_with(vec![c_var_atom("X")], vec![c_var_atom("C")]),
        "c_try.evars",
    );
    assert_body_bad_shape(
        try_with(
            vec![c_var_atom("X")],
            vec![
                c_var_atom("A"),
                c_var_atom("B"),
                c_var_atom("C"),
                c_var_atom("D"),
            ],
        ),
        "c_try.evars",
    );
}

#[test]
fn bigint_variable_ids_that_fit_i64_decode_as_integers() {
    use erly_etf::{BigInt, Sign};
    use erly_syntax::core_erlang::VarName;

    // 2^40 does not fit Term::Integer (i32) but fits i64.
    let big = |sign, digits: Vec<u8>| {
        Term::Tuple(vec![
            atom_term("c_var"),
            nil(),
            Term::BigInt(BigInt { sign, digits }),
        ])
    };
    let name_of = |term: Term| {
        let module = from_term(&module_with_body("m", "f", term)).unwrap();
        let Cerl::Fun(fun) = &module.defs[0].1 else {
            panic!("expected fun")
        };
        let Cerl::Var(var) = fun.body.as_ref() else {
            panic!("expected var")
        };
        var.name.clone()
    };
    assert_eq!(
        name_of(big(Sign::Positive, vec![0, 0, 0, 0, 0, 1])),
        VarName::Integer(1 << 40)
    );
    assert_eq!(
        name_of(big(Sign::Negative, vec![0, 0, 0, 0, 0, 0, 0, 128])),
        VarName::Integer(i64::MIN)
    );
    assert!(matches!(
        name_of(big(Sign::Positive, vec![0, 0, 0, 0, 0, 0, 0, 128])),
        VarName::BigInt(_)
    ));
}

#[test]
fn compiler_shapes_with_two_exception_binders_and_nested_bases_decode() {
    // `f(X) when length(X) > 0 -> yes; f(_) -> no.` compiles the guard to a
    // try with two exception binders (`catch <T,R> -> false`).
    let try_node = Term::Tuple(vec![
        atom_term("c_try"),
        nil(),
        c_literal_atom("guard"),
        proper_list(vec![c_var_atom("Try")]),
        c_var_atom("Try"),
        proper_list(vec![c_var_atom("T"), c_var_atom("R")]),
        c_literal_atom("false"),
    ]);
    from_term(&module_with_body("m", "f", try_node)).expect("two exception binders decode");

    // `~{'outer'=>X|~{'inner'=>X}~}~`: a map update whose base is a map.
    let inner = c_map_with(
        empty_map_literal(),
        vec![Term::Tuple(vec![
            atom_term("c_map_pair"),
            nil(),
            c_literal_atom("assoc"),
            c_literal_atom("inner"),
            c_var_atom("X"),
        ])],
    );
    let outer = c_map_with(inner, vec![map_pair_with_op(c_literal_atom("assoc"))]);
    from_term(&module_with_body("m", "f", outer)).expect("nested map base decodes");

    // A record update whose base is another record expression.
    let record = |arg: Term| {
        Term::Tuple(vec![
            atom_term("c_record"),
            nil(),
            arg,
            c_literal_atom("r"),
            nil(),
        ])
    };
    let nested = record(record(c_var_atom("R")));
    from_term(&module_with_body("m", "f", nested)).expect("nested record base decodes");
}

#[test]
fn arity_accepts_u32_max_and_rejects_the_next_value() {
    use erly_etf::{BigInt, Sign};
    let fname = |digits: Vec<u8>| {
        Term::Tuple(vec![
            atom_term("c_var"),
            nil(),
            Term::Tuple(vec![
                atom_term("big_fn"),
                Term::BigInt(BigInt {
                    sign: Sign::Positive,
                    digits,
                }),
            ]),
        ])
    };
    // 4294967295 = u32::MAX
    from_term(&module_with_body("m", "f", fname(vec![0xff; 4]))).expect("u32::MAX arity");
    // 4294967296 = u32::MAX + 1
    assert_body_bad_shape(fname(vec![0, 0, 0, 0, 1]), "c_fname");
}

// ---------------------------------------------------------------------------
// Role contracts at structural boundaries
// ---------------------------------------------------------------------------

#[test]
fn alias_binder_must_be_a_c_var() {
    // {c_alias, [], {c_literal, [], x}, {c_var, [], "A"}}: cerl.erl
    // defines the alias binder as a variable and core_lint enforces it.
    let alias = Term::Tuple(vec![
        atom_term("c_alias"),
        nil(),
        c_literal_atom("x"),
        c_var_atom("A"),
    ]);
    assert_bad_shape(&module_with_body("m", "f", alias), "c_alias.var");
}

#[test]
fn primop_name_must_be_an_atom_literal() {
    // {c_primop, [], {c_var, [], "foo"}, []}: the primop name role is
    // an atom literal per cerl.erl and core_lint.
    let primop = Term::Tuple(vec![atom_term("c_primop"), nil(), c_var_atom("foo"), nil()]);
    assert_bad_shape(&module_with_body("m", "f", primop), "c_primop.name");
}

#[test]
fn binary_segment_with_wrong_tag_is_rejected() {
    // A 7-tuple whose children all decode as valid cerl nodes is still
    // not a segment without the c_bitstr discriminator. The pre-fix
    // reader accepted exactly this payload as a c_bitstr.
    let impostor = Term::Tuple(vec![
        atom_term("c_apply"),
        nil(),
        c_var_atom("V"),
        c_var_atom("S"),
        c_var_atom("U"),
        c_var_atom("T"),
        c_var_atom("F"),
    ]);
    let segments = proper_list(vec![impostor]);
    let binary = Term::Tuple(vec![atom_term("c_binary"), nil(), segments]);
    assert_bad_shape(&module_with_body("m", "f", binary), "c_binary.segments");
}

#[test]
fn anno_bigint_line_only_no_wrapper() {
    // A BigInt line carrier is an integer per core_pp's strip_line and
    // must be stripped like any other line annotation.
    let lit_with_bigint_anno = Term::Tuple(vec![
        atom_term("c_literal"),
        Term::List {
            elements: vec![Term::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits: vec![42],
            })],
            tail: Box::new(nil()),
        },
        atom_term("ok"),
    ]);
    let term = module_with_body("m", "f", lit_with_bigint_anno);
    let module = from_term(&term).expect("module with BigInt line-anno literal should decode");
    let output = render(&module).unwrap();
    assert!(
        !output.contains("-|"),
        "BigInt line anno should be stripped; got: {output}"
    );
}
