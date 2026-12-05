// Per-expression unit tests for the erly-erl-ast expression parser.
//
// Each test constructs a hand-assembled `Term` matching an absform wire shape
// and asserts the expected `Expr` (or `ParseError`).  No I/O; no compiled
// BEAM bytes.  Real-fixture and oracle suites live in tests/realotp/.
//
// `parse_expr` and `parse_clause` are re-exported as `pub #[doc(hidden)]`
// items under `erly_syntax::erl_ast` so integration tests can reach them.
// They do not appear in the rendered crate docs.

use erly_etf::Term;
use erly_symbols::Atom;
use erly_syntax::erl_ast::{
    Anno, BinOpKind, BinTypeSpec, Expr, MapEntry, MapEntryKind, ParseError, Qualifier,
    RecordFieldInitName, RecordName, UnaryOpKind,
};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

mod common {
    use erly_etf::Term;
    use erly_symbols::Atom;

    pub fn term_atom(s: &str) -> Term {
        Term::Atom(Atom::known(s))
    }

    pub fn small_int(n: u8) -> Term {
        Term::SmallInteger(n)
    }

    pub fn int_i32(n: i32) -> Term {
        Term::Integer(n)
    }

    pub fn tuple(elems: Vec<Term>) -> Term {
        Term::Tuple(elems)
    }

    pub fn list(elems: Vec<Term>) -> Term {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }

    pub fn nil() -> Term {
        Term::Nil
    }

    /// {atom, ANNO, A}
    pub fn atom_expr(line: u8, a: &str) -> Term {
        tuple(vec![term_atom("atom"), small_int(line), term_atom(a)])
    }

    /// {integer, ANNO, N}
    pub fn integer_expr(line: u8, n: i32) -> Term {
        tuple(vec![term_atom("integer"), small_int(line), int_i32(n)])
    }

    /// {var, ANNO, V}
    pub fn var_expr(line: u8, name: &str) -> Term {
        tuple(vec![term_atom("var"), small_int(line), term_atom(name)])
    }

    /// {nil, ANNO}
    pub fn nil_expr(line: u8) -> Term {
        tuple(vec![term_atom("nil"), small_int(line)])
    }

    /// {clause, ANNO, Patterns, Guards, Body}
    pub fn clause(line: u8, patterns: Vec<Term>, guards: Vec<Term>, body: Vec<Term>) -> Term {
        tuple(vec![
            term_atom("clause"),
            small_int(line),
            list(patterns),
            list(guards),
            list(body),
        ])
    }
}

use common::*;
use erly_syntax::erl_ast::{parse_clause, parse_expr};

// ---------------------------------------------------------------------------
// Literals
// ---------------------------------------------------------------------------

#[test]
fn expr_atom_literal() {
    let term = atom_expr(1, "ok");
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Atom {
            value: "ok".parse().unwrap(),
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_atom_true() {
    let term = atom_expr(2, "true");
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Atom {
            value: "true".parse().unwrap(),
            anno: Anno::new(2),
        }
    );
}

#[test]
fn expr_integer_small() {
    let term = integer_expr(1, 42);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Integer {
            value: 42,
            anno: Anno::new(1)
        }
    );
}

#[test]
fn expr_integer_negative() {
    let term = integer_expr(1, -7);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Integer {
            value: -7,
            anno: Anno::new(1)
        }
    );
}

#[test]
fn expr_big_integer() {
    use erly_etf::{BigInt, Sign};
    // A value beyond i64: 2^64 (little-endian, 9 bytes: 0x00*8 + 0x01)
    let big = BigInt {
        sign: Sign::Positive,
        digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1], // 2^64
    };
    let term = Term::Tuple(vec![
        term_atom("integer"),
        small_int(1),
        Term::BigInt(big.clone()),
    ]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::BigInteger {
            value: big,
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_float() {
    use erly_etf::EtfFloat;
    let f = EtfFloat::try_from(2.71_f64).unwrap();
    let term = Term::Tuple(vec![term_atom("float"), small_int(1), Term::Float(f)]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Float {
            value: f,
            anno: Anno::new(1)
        }
    );
}

#[test]
fn expr_char() {
    // {char, 1, 65}  -- 'A'
    let term = tuple(vec![term_atom("char"), small_int(1), small_int(65)]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Char {
            value: 65,
            anno: Anno::new(1)
        }
    );
}

#[test]
fn expr_string_codepoints() {
    // {string, 1, [104, 105]}  -- "hi"
    let codepoints: Vec<Term> = vec![small_int(104), small_int(105)];
    let term = tuple(vec![term_atom("string"), small_int(1), list(codepoints)]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::String {
            value: vec![104, 105],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_string_empty() {
    // {string, 1, []}
    let term = tuple(vec![term_atom("string"), small_int(1), nil()]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::String {
            value: vec![],
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// Variables / structural
// ---------------------------------------------------------------------------

#[test]
fn expr_var() {
    let term = var_expr(1, "X");
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Var {
            name: "X".parse().unwrap(),
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_var_underscore() {
    let term = var_expr(1, "_");
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Var {
            name: "_".parse().unwrap(),
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_match() {
    // {match, 1, {var, 1, 'X'}, {integer, 1, 0}}
    let term = tuple(vec![
        term_atom("match"),
        small_int(1),
        var_expr(1, "X"),
        integer_expr(1, 0),
    ]);
    let expr = parse_expr(term).unwrap();
    let expected_pat = Box::new(Expr::Var {
        name: "X".parse().unwrap(),
        anno: Anno::new(1),
    });
    let expected_val = Box::new(Expr::Integer {
        value: 0,
        anno: Anno::new(1),
    });
    assert_eq!(
        expr,
        Expr::Match {
            pattern: expected_pat,
            expr: expected_val,
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_maybe_match() {
    // {maybe_match, 1, {var, 1, 'X'}, {atom, 1, ok}}
    let term = tuple(vec![
        term_atom("maybe_match"),
        small_int(1),
        var_expr(1, "X"),
        atom_expr(1, "ok"),
    ]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::MaybeMatch {
            pattern: Box::new(Expr::Var {
                name: "X".parse().unwrap(),
                anno: Anno::new(1),
            }),
            expr: Box::new(Expr::Atom {
                value: "ok".parse().unwrap(),
                anno: Anno::new(1),
            }),
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_nil() {
    let term = nil_expr(1);
    let expr = parse_expr(term).unwrap();
    assert_eq!(expr, Expr::Nil { anno: Anno::new(1) });
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

#[test]
fn expr_tuple_empty() {
    // {tuple, 1, []}
    let term = tuple(vec![term_atom("tuple"), small_int(1), nil()]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Tuple {
            elements: vec![],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_tuple_two_elements() {
    // {tuple, 1, [{atom, 1, a}, {integer, 1, 1}]}
    let elems = list(vec![atom_expr(1, "a"), integer_expr(1, 1)]);
    let term = tuple(vec![term_atom("tuple"), small_int(1), elems]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Tuple {
            elements: vec![
                Expr::Atom {
                    value: "a".parse().unwrap(),
                    anno: Anno::new(1),
                },
                Expr::Integer {
                    value: 1,
                    anno: Anno::new(1),
                },
            ],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_cons() {
    // {cons, 1, {atom, 1, h}, {nil, 1}}
    let term = tuple(vec![
        term_atom("cons"),
        small_int(1),
        atom_expr(1, "h"),
        nil_expr(1),
    ]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Cons {
            head: Box::new(Expr::Atom {
                value: "h".parse().unwrap(),
                anno: Anno::new(1),
            }),
            tail: Box::new(Expr::Nil { anno: Anno::new(1) }),
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_map_construction() {
    // {map, 1, [{map_field_assoc, 1, {atom, 1, k}, {atom, 1, v}}]}
    let entry = tuple(vec![
        term_atom("map_field_assoc"),
        small_int(1),
        atom_expr(1, "k"),
        atom_expr(1, "v"),
    ]);
    let term = tuple(vec![term_atom("map"), small_int(1), list(vec![entry])]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Map { entries, anno } => {
            assert_eq!(anno, Anno::new(1));
            assert_eq!(
                entries,
                vec![MapEntry {
                    kind: MapEntryKind::Assoc,
                    key: Expr::Atom {
                        value: "k".parse().unwrap(),
                        anno: Anno::new(1),
                    },
                    value: Expr::Atom {
                        value: "v".parse().unwrap(),
                        anno: Anno::new(1),
                    },
                    anno: Anno::new(1),
                }]
            );
        }
        other => panic!("expected Map, got {other:?}"),
    }
}

#[test]
fn expr_map_update() {
    // {map, 1, {var, 1, 'M'}, [{map_field_exact, 1, {atom, 1, k}, {atom, 1, v}}]}
    let entry = tuple(vec![
        term_atom("map_field_exact"),
        small_int(1),
        atom_expr(1, "k"),
        atom_expr(1, "v"),
    ]);
    let term = tuple(vec![
        term_atom("map"),
        small_int(1),
        var_expr(1, "M"),
        list(vec![entry]),
    ]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::MapUpdate {
            base: Box::new(Expr::Var {
                name: "M".parse().unwrap(),
                anno: Anno::new(1),
            }),
            entries: vec![MapEntry {
                kind: MapEntryKind::Exact,
                key: Expr::Atom {
                    value: "k".parse().unwrap(),
                    anno: Anno::new(1),
                },
                value: Expr::Atom {
                    value: "v".parse().unwrap(),
                    anno: Anno::new(1),
                },
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_bin_empty() {
    // {bin, 1, []}
    let term = tuple(vec![term_atom("bin"), small_int(1), nil()]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::Bin {
            elements: vec![],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_bin_element_default_size_and_type() {
    // {bin, 1, [{bin_element, 1, {var, 1, 'X'}, default, default}]}
    let elem = tuple(vec![
        term_atom("bin_element"),
        small_int(1),
        var_expr(1, "X"),
        term_atom("default"),
        term_atom("default"),
    ]);
    let term = tuple(vec![term_atom("bin"), small_int(1), list(vec![elem])]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Bin { elements, .. } => {
            assert_eq!(elements.len(), 1);
            assert!(elements[0].size.is_none());
            assert!(elements[0].type_specs.is_empty());
        }
        other => panic!("expected Bin, got {other:?}"),
    }
}

#[test]
fn expr_bin_element_with_size_and_typespecs() {
    // {bin, 1, [{bin_element, 1, {var, 1, 'X'}, {integer, 1, 8}, [integer, big, signed, {unit, 1}]}]}
    let specs = list(vec![
        term_atom("integer"),
        term_atom("big"),
        term_atom("signed"),
        tuple(vec![term_atom("unit"), small_int(1)]),
    ]);
    let elem = tuple(vec![
        term_atom("bin_element"),
        small_int(1),
        var_expr(1, "X"),
        integer_expr(1, 8),
        specs,
    ]);
    let term = tuple(vec![term_atom("bin"), small_int(1), list(vec![elem])]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Bin { elements, .. } => {
            assert_eq!(
                elements[0].value.as_ref(),
                &Expr::Var {
                    name: "X".parse().unwrap(),
                    anno: Anno::new(1),
                }
            );
            assert_eq!(
                elements[0].size.as_deref(),
                Some(&Expr::Integer {
                    value: 8,
                    anno: Anno::new(1),
                })
            );
            let specs = &elements[0].type_specs;
            assert_eq!(
                specs,
                &[
                    BinTypeSpec::Type {
                        name: Atom::known("integer"),
                    },
                    BinTypeSpec::Endianness {
                        name: Atom::known("big"),
                    },
                    BinTypeSpec::Sign {
                        name: Atom::known("signed"),
                    },
                    BinTypeSpec::Unit { size: 1 },
                ]
            );
        }
        other => panic!("expected Bin, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

#[test]
fn expr_record_construction() {
    // {record, 1, point, [{record_field, 1, {atom,1,x}, {integer, 1, 0}}]}
    // OTP wraps field names in {atom, ANNO, Name} expression nodes.
    let field = tuple(vec![
        term_atom("record_field"),
        small_int(1),
        atom_expr(1, "x"),
        integer_expr(1, 0),
    ]);
    let term = tuple(vec![
        term_atom("record"),
        small_int(1),
        term_atom("point"),
        list(vec![field]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Record {
            base, name, fields, ..
        } => {
            assert!(base.is_none());
            assert_eq!(name, RecordName::local(Atom::known("point")));
            assert_eq!(fields.len(), 1);
        }
        other => panic!("expected Record, got {other:?}"),
    }
}

#[test]
fn expr_remote_record_construction() {
    let field = tuple(vec![
        term_atom("record_field"),
        small_int(1),
        atom_expr(1, "x"),
        integer_expr(1, 0),
    ]);
    let term = tuple(vec![
        term_atom("record"),
        small_int(1),
        tuple(vec![term_atom("m"), term_atom("point")]),
        list(vec![field]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Record { name, fields, .. } => {
            assert_eq!(
                name,
                RecordName::remote(Atom::known("m"), Atom::known("point"))
            );
            assert_eq!(fields.len(), 1);
        }
        other => panic!("expected Record, got {other:?}"),
    }
}

#[test]
fn expr_wildcard_record_construction() {
    let field = tuple(vec![
        term_atom("record_field"),
        small_int(1),
        atom_expr(1, "x"),
        integer_expr(1, 0),
    ]);
    let term = tuple(vec![
        term_atom("record"),
        small_int(1),
        Term::Nil,
        list(vec![field]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Record { name, fields, .. } => {
            assert_eq!(name, RecordName::Wildcard);
            assert_eq!(fields.len(), 1);
        }
        other => panic!("expected Record, got {other:?}"),
    }
}

/// OTP emits `{var, ANNO, '_'}` for the wildcard field name in a record
/// field initialiser: `#r{_ = P}`.  See `erl_parse.yrl:490` and
/// `erl_lint.erl:3690`.
#[test]
fn expr_record_field_init_wildcard_var() {
    // {record, 1, r, [{record_field, 1, {var,1,'_'}, {var,1,'P'}}]}
    let field = tuple(vec![
        term_atom("record_field"),
        small_int(1),
        var_expr(1, "_"), // OTP emits {var, ANNO, '_'} for the wildcard
        var_expr(1, "P"),
    ]);
    let term = tuple(vec![
        term_atom("record"),
        small_int(1),
        term_atom("r"),
        list(vec![field]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Record { name, fields, .. } => {
            assert_eq!(name, RecordName::local(Atom::known("r")));
            assert_eq!(fields.len(), 1);
            assert_eq!(fields[0].name, RecordFieldInitName::Wildcard);
        }
        other => panic!("expected Record with wildcard field, got {other:?}"),
    }
}

/// A field actually named `'_'` arrives as `{atom, ANNO, '_'}` -- an
/// ordinary declared field, not the wildcard. The two shapes are distinct
/// grammar roles (`erl_parse.yrl` `record_field` productions) and must
/// stay distinct so a quoted-atom field never renders as the wildcard.
#[test]
fn expr_record_field_init_named_underscore_atom() {
    // {record, 1, r, [{record_field, 1, {atom,1,'_'}, {var,1,'P'}}]}
    let field = tuple(vec![
        term_atom("record_field"),
        small_int(1),
        atom_expr(1, "_"),
        var_expr(1, "P"),
    ]);
    let term = tuple(vec![
        term_atom("record"),
        small_int(1),
        term_atom("r"),
        list(vec![field]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Record { name, fields, .. } => {
            assert_eq!(name, RecordName::local(Atom::known("r")));
            assert_eq!(fields.len(), 1);
            assert_eq!(fields[0].name, RecordFieldInitName::Named(Atom::known("_")));
        }
        other => panic!("expected Record with named field, got {other:?}"),
    }
}

#[test]
fn expr_record_update() {
    // {record, 1, {var,1,'P'}, point, [{record_field, 1, {atom,1,x}, {integer,1,5}}]}
    // OTP wraps field names in {atom, ANNO, Name} expression nodes.
    let field = tuple(vec![
        term_atom("record_field"),
        small_int(1),
        atom_expr(1, "x"),
        integer_expr(1, 5),
    ]);
    let term = tuple(vec![
        term_atom("record"),
        small_int(1),
        var_expr(1, "P"),
        term_atom("point"),
        list(vec![field]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Record {
            base, name, fields, ..
        } => {
            assert_eq!(
                base.as_deref(),
                Some(&Expr::Var {
                    name: "P".parse().unwrap(),
                    anno: Anno::new(1),
                }),
                "the update base is the retained expression"
            );
            assert_eq!(name, RecordName::local(Atom::known("point")));
            assert_eq!(fields.len(), 1);
            assert_eq!(fields[0].name, RecordFieldInitName::Named(Atom::known("x")));
            assert_eq!(
                fields[0].value,
                Expr::Integer {
                    value: 5,
                    anno: Anno::new(1),
                }
            );
        }
        other => panic!("expected Record with base, got {other:?}"),
    }
}

#[test]
fn expr_record_field_access() {
    // {record_field, 1, {var,1,'P'}, point, {atom,1,x}}
    // OTP wraps the field name in an {atom, ANNO, Name} expression node.
    let term = tuple(vec![
        term_atom("record_field"),
        small_int(1),
        var_expr(1, "P"),
        term_atom("point"),
        atom_expr(1, "x"),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::RecordFieldAccess { name, field, .. } => {
            assert_eq!(name, RecordName::local(Atom::known("point")));
            assert_eq!(field.as_str(), "x");
        }
        other => panic!("expected RecordFieldAccess, got {other:?}"),
    }
}

#[test]
fn expr_remote_record_field_access() {
    let term = tuple(vec![
        term_atom("record_field"),
        small_int(1),
        var_expr(1, "P"),
        tuple(vec![term_atom("m"), term_atom("point")]),
        atom_expr(1, "x"),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::RecordFieldAccess { name, field, .. } => {
            assert_eq!(
                name,
                RecordName::remote(Atom::known("m"), Atom::known("point"))
            );
            assert_eq!(field.as_str(), "x");
        }
        other => panic!("expected RecordFieldAccess, got {other:?}"),
    }
}

#[test]
fn expr_wildcard_record_field_access() {
    let term = tuple(vec![
        term_atom("record_field"),
        small_int(1),
        var_expr(1, "P"),
        Term::Nil,
        atom_expr(1, "x"),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::RecordFieldAccess { name, field, .. } => {
            assert_eq!(name, RecordName::Wildcard);
            assert_eq!(field.as_str(), "x");
        }
        other => panic!("expected RecordFieldAccess, got {other:?}"),
    }
}

#[test]
fn expr_record_index() {
    // {record_index, 1, point, {atom,1,x}}
    // OTP wraps the field name in an {atom, ANNO, Name} expression node.
    let term = tuple(vec![
        term_atom("record_index"),
        small_int(1),
        term_atom("point"),
        atom_expr(1, "x"),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::RecordIndex { name, field, .. } => {
            assert_eq!(name.as_str(), "point");
            assert_eq!(field.as_str(), "x");
        }
        other => panic!("expected RecordIndex, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Operators
// ---------------------------------------------------------------------------

#[test]
fn expr_binop_add() {
    // {op, 1, '+', {integer, 1, 1}, {integer, 1, 2}}
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("+"),
        integer_expr(1, 1),
        integer_expr(1, 2),
    ]);
    let expr = parse_expr(term).unwrap();
    assert_eq!(
        expr,
        Expr::BinOp {
            op: BinOpKind::Add,
            left: Box::new(Expr::Integer {
                value: 1,
                anno: Anno::new(1),
            }),
            right: Box::new(Expr::Integer {
                value: 2,
                anno: Anno::new(1),
            }),
            anno: Anno::new(1),
        }
    );
}

#[test]
fn expr_binop_send() {
    // {op, 1, '!', {var, 1, 'Pid'}, {atom, 1, msg}}
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("!"),
        var_expr(1, "Pid"),
        atom_expr(1, "msg"),
    ]);
    let expr = parse_expr(term).unwrap();
    assert!(matches!(
        expr,
        Expr::BinOp {
            op: BinOpKind::Send,
            ..
        }
    ));
}

#[test]
fn expr_binop_exact_eq() {
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("=:="),
        var_expr(1, "A"),
        var_expr(1, "B"),
    ]);
    let expr = parse_expr(term).unwrap();
    assert!(matches!(
        expr,
        Expr::BinOp {
            op: BinOpKind::ExactEq,
            ..
        }
    ));
}

#[test]
fn expr_binop_andalso() {
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("andalso"),
        atom_expr(1, "true"),
        atom_expr(1, "false"),
    ]);
    let expr = parse_expr(term).unwrap();
    assert!(matches!(
        expr,
        Expr::BinOp {
            op: BinOpKind::AndAlso,
            ..
        }
    ));
}

#[test]
fn expr_binop_list_append() {
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("++"),
        nil_expr(1),
        nil_expr(1),
    ]);
    let expr = parse_expr(term).unwrap();
    assert!(matches!(
        expr,
        Expr::BinOp {
            op: BinOpKind::ListAppend,
            ..
        }
    ));
}

#[test]
fn expr_unary_minus() {
    // {op, 1, '-', {integer, 1, 5}}
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("-"),
        integer_expr(1, 5),
    ]);
    let expr = parse_expr(term).unwrap();
    assert!(matches!(
        expr,
        Expr::UnaryOp {
            op: UnaryOpKind::Minus,
            ..
        }
    ));
}

#[test]
fn expr_unary_not() {
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("not"),
        atom_expr(1, "true"),
    ]);
    let expr = parse_expr(term).unwrap();
    assert!(matches!(
        expr,
        Expr::UnaryOp {
            op: UnaryOpKind::Not,
            ..
        }
    ));
}

#[test]
fn expr_unary_bnot() {
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("bnot"),
        integer_expr(1, 0),
    ]);
    let expr = parse_expr(term).unwrap();
    assert!(matches!(
        expr,
        Expr::UnaryOp {
            op: UnaryOpKind::Bnot,
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

#[test]
fn expr_local_call() {
    // {call, 1, {atom, 1, foo}, [{integer, 1, 1}]}
    let term = tuple(vec![
        term_atom("call"),
        small_int(1),
        atom_expr(1, "foo"),
        list(vec![integer_expr(1, 1)]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Call { callee, args, .. } => {
            assert!(matches!(*callee, Expr::Atom { .. }));
            assert_eq!(args.len(), 1);
        }
        other => panic!("expected Call, got {other:?}"),
    }
}

#[test]
fn expr_remote_call() {
    // {call, 1, {remote, 1, {atom, 1, lists}, {atom, 1, map}}, []}
    let remote = tuple(vec![
        term_atom("remote"),
        small_int(1),
        atom_expr(1, "lists"),
        atom_expr(1, "map"),
    ]);
    let term = tuple(vec![term_atom("call"), small_int(1), remote, nil()]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Call { callee, args, anno } => {
            assert_eq!(
                *callee,
                Expr::Remote {
                    module: Box::new(Expr::Atom {
                        value: "lists".parse().unwrap(),
                        anno: Anno::new(1),
                    }),
                    function: Box::new(Expr::Atom {
                        value: "map".parse().unwrap(),
                        anno: Anno::new(1),
                    }),
                    anno: Anno::new(1),
                },
                "callee keeps the remote module/function pair"
            );
            assert!(args.is_empty());
            assert_eq!(anno, Anno::new(1));
        }
        other => panic!("expected Call with Remote callee, got {other:?}"),
    }
}

#[test]
fn expr_remote() {
    // {remote, 1, {atom, 1, erlang}, {atom, 1, self}}
    let term = tuple(vec![
        term_atom("remote"),
        small_int(1),
        atom_expr(1, "erlang"),
        atom_expr(1, "self"),
    ]);
    let expr = parse_expr(term).unwrap();
    assert!(matches!(expr, Expr::Remote { .. }));
}

// ---------------------------------------------------------------------------
// Funs
// ---------------------------------------------------------------------------

#[test]
fn expr_local_fun_ref() {
    // {'fun', 1, {function, foo, 2}}
    // OTP emits bare atom/integer for the two-position form; the parser
    // wraps them as Expr::Atom / Expr::Integer.
    let body = tuple(vec![term_atom("function"), term_atom("foo"), small_int(2)]);
    let term = tuple(vec![term_atom("fun"), small_int(1), body]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::LocalFun {
            module,
            name,
            arity,
            ..
        } => {
            assert!(module.is_none());
            assert!(
                matches!(*name, Expr::Atom { ref value, .. } if value.as_str() == "foo"),
                "expected Atom(foo), got {name:?}"
            );
            assert!(
                matches!(*arity, Expr::Integer { value: 2, .. }),
                "expected Integer(2), got {arity:?}"
            );
        }
        other => panic!("expected LocalFun, got {other:?}"),
    }
}

#[test]
fn expr_remote_fun_ref() {
    // {'fun', 1, {function, {atom,1,lists}, {atom,1,map}, {integer,1,2}}}
    // OTP wraps module, function, and arity as full expression nodes for
    // the four-position (remote) form.
    let body = tuple(vec![
        term_atom("function"),
        atom_expr(1, "lists"),
        atom_expr(1, "map"),
        integer_expr(1, 2),
    ]);
    let term = tuple(vec![term_atom("fun"), small_int(1), body]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::LocalFun {
            module,
            name,
            arity,
            ..
        } => {
            let m = module.expect("module should be Some for remote fun ref");
            assert!(
                matches!(*m, Expr::Atom { ref value, .. } if value.as_str() == "lists"),
                "expected Atom(lists), got {m:?}"
            );
            assert!(
                matches!(*name, Expr::Atom { ref value, .. } if value.as_str() == "map"),
                "expected Atom(map), got {name:?}"
            );
            assert!(
                matches!(*arity, Expr::Integer { value: 2, .. }),
                "expected Integer(2), got {arity:?}"
            );
        }
        other => panic!("expected LocalFun (remote), got {other:?}"),
    }
}

#[test]
fn expr_variable_module_fun_ref() {
    // {'fun', 1, {function, {var,1,'Mod'}, {atom,1,handle_call}, {integer,1,3}}}
    // OTP's fun grammar (erl_parse.yrl:528,533) admits an atom or a
    // variable in the module slot: `fun Mod:handle_call/3` with a variable
    // Mod parses as LocalFun carrying module=Some(Var(Mod)).
    let body = tuple(vec![
        term_atom("function"),
        var_expr(1, "Mod"),
        atom_expr(1, "handle_call"),
        integer_expr(1, 3),
    ]);
    let term = tuple(vec![term_atom("fun"), small_int(1), body]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::LocalFun {
            module,
            name,
            arity,
            ..
        } => {
            let m = module.expect("module should be Some for variable-module fun ref");
            assert!(
                matches!(*m, Expr::Var { ref name, .. } if name.as_str() == "Mod"),
                "expected Var(Mod), got {m:?}"
            );
            assert_eq!(m.anno(), &Anno::new(1), "module node keeps its anno");
            assert!(
                matches!(*name, Expr::Atom { ref value, .. } if value.as_str() == "handle_call"),
                "expected Atom(handle_call), got {name:?}"
            );
            assert_eq!(name.anno(), &Anno::new(1), "name node keeps its anno");
            assert!(
                matches!(*arity, Expr::Integer { value: 3, .. }),
                "expected Integer(3), got {arity:?}"
            );
            assert_eq!(arity.anno(), &Anno::new(1), "arity node keeps its anno");
        }
        other => panic!("expected LocalFun (variable-module), got {other:?}"),
    }
}

#[test]
fn expr_lambda_fun() {
    // {'fun', 1, {clauses, [{clause, 1, [], [], [{atom, 1, ok}]}]}}
    let cl = clause(1, vec![], vec![], vec![atom_expr(1, "ok")]);
    let body = tuple(vec![term_atom("clauses"), list(vec![cl])]);
    let term = tuple(vec![term_atom("fun"), small_int(1), body]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::LambdaFun { clauses, .. } => {
            assert_eq!(clauses.len(), 1);
        }
        other => panic!("expected LambdaFun, got {other:?}"),
    }
}

#[test]
fn expr_named_fun() {
    // {named_fun, 1, 'Loop', [{clause, 1, [], [], [{atom, 1, ok}]}]}
    let cl = clause(1, vec![], vec![], vec![atom_expr(1, "ok")]);
    let term = tuple(vec![
        term_atom("named_fun"),
        small_int(1),
        term_atom("Loop"),
        list(vec![cl]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::NamedFun { name, clauses, .. } => {
            assert_eq!(name.as_str(), "Loop");
            assert_eq!(clauses.len(), 1);
        }
        other => panic!("expected NamedFun, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Control flow
// ---------------------------------------------------------------------------

#[test]
fn expr_case() {
    // {'case', 1, {var, 1, 'X'}, [{clause, 1, [{atom, 1, ok}], [], [{atom, 1, success}]}]}
    let cl = clause(
        1,
        vec![atom_expr(1, "ok")],
        vec![],
        vec![atom_expr(1, "success")],
    );
    let term = tuple(vec![
        term_atom("case"),
        small_int(1),
        var_expr(1, "X"),
        list(vec![cl]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Case {
            subject,
            clauses,
            anno,
        } => {
            assert_eq!(anno, Anno::new(1));
            assert!(matches!(*subject, Expr::Var { .. }));
            assert_eq!(clauses.len(), 1);
            assert_eq!(clauses[0].patterns.len(), 1);
            assert!(clauses[0].guards.is_empty());
            assert_eq!(clauses[0].body.len(), 1);
        }
        other => panic!("expected Case, got {other:?}"),
    }
}

#[test]
fn expr_if() {
    // {'if', 1, [{clause, 1, [], [[{atom, 1, true}]], [{atom, 1, ok}]}]}
    // Guard: [[{atom, 1, true}]] -- one alternative, one test
    let guard_seq = list(vec![list(vec![atom_expr(1, "true")])]);
    let cl = tuple(vec![
        term_atom("clause"),
        small_int(1),
        nil(),
        guard_seq,
        list(vec![atom_expr(1, "ok")]),
    ]);
    let term = tuple(vec![term_atom("if"), small_int(1), list(vec![cl])]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::If { clauses, .. } => {
            assert_eq!(clauses.len(), 1);
            // clause has no patterns (if clause)
            assert!(clauses[0].patterns.is_empty());
            // one guard alternative with one test
            assert_eq!(clauses[0].guards.len(), 1);
            assert_eq!(clauses[0].guards[0].len(), 1);
        }
        other => panic!("expected If, got {other:?}"),
    }
}

#[test]
fn expr_receive_no_after() {
    // {'receive', 1, [{clause, 1, [{var, 1, '_'}], [], [{atom, 1, ok}]}]}
    let cl = clause(1, vec![var_expr(1, "_")], vec![], vec![atom_expr(1, "ok")]);
    let term = tuple(vec![term_atom("receive"), small_int(1), list(vec![cl])]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Receive {
            clauses,
            after_clause,
            ..
        } => {
            assert_eq!(clauses.len(), 1);
            assert!(after_clause.is_none());
        }
        other => panic!("expected Receive, got {other:?}"),
    }
}

#[test]
fn expr_receive_with_after() {
    // {'receive', 1, [], {integer, 1, 5000}, [{atom, 1, timeout}]}
    let term = tuple(vec![
        term_atom("receive"),
        small_int(1),
        nil(),
        integer_expr(1, 5000),
        list(vec![atom_expr(1, "timeout")]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Receive {
            clauses,
            after_clause,
            ..
        } => {
            assert!(clauses.is_empty());
            let after = after_clause.expect("expected after clause");
            assert_eq!(
                *after.timeout,
                Expr::Integer {
                    value: 5000,
                    anno: Anno::new(1),
                },
                "the after timeout is the retained expression"
            );
            assert_eq!(
                after.body,
                vec![Expr::Atom {
                    value: "timeout".parse().unwrap(),
                    anno: Anno::new(1),
                }],
                "the after body is the retained expression"
            );
            assert_eq!(after.anno, Anno::new(1));
        }
        other => panic!("expected Receive with after, got {other:?}"),
    }
}

#[test]
fn expr_try_catch_only() {
    // {'try', 1, [{atom, 1, ok}], [], [{clause, ...}], []}
    //
    // The catch clause uses the class/reason/stack pattern envelope OTP's
    // grammar builds for every source `catch` clause
    // (`erl_parse.yrl` try_clause -> {tuple, A, [{atom,A,Class}, Reason, Stack]}).
    let catch_pattern = tuple(vec![
        term_atom("tuple"),
        small_int(1),
        list(vec![
            atom_expr(1, "throw"),
            var_expr(1, "_"),
            var_expr(1, "_"),
        ]),
    ]);
    let catch_cl = clause(1, vec![catch_pattern], vec![], vec![atom_expr(1, "caught")]);
    let term = tuple(vec![
        term_atom("try"),
        small_int(1),
        list(vec![atom_expr(1, "ok")]),
        nil(),
        list(vec![catch_cl]),
        nil(),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Try {
            body,
            of_clauses,
            catch_clauses,
            after_body,
            ..
        } => {
            assert_eq!(body.len(), 1);
            assert!(of_clauses.is_empty());
            assert_eq!(catch_clauses.len(), 1);
            let caught = &catch_clauses[0];
            assert_eq!(
                caught.patterns.len(),
                1,
                "the envelope tuple is the clause pattern"
            );
            assert!(matches!(
                &caught.patterns[0],
                Expr::Tuple { elements, .. } if elements.len() == 3
            ));
            assert!(after_body.is_empty());
        }
        other => panic!("expected Try, got {other:?}"),
    }
}

#[test]
fn expr_try_with_after() {
    // {'try', 1, [{atom, 1, ok}], [], [], [{atom, 1, cleanup}]}
    let term = tuple(vec![
        term_atom("try"),
        small_int(1),
        list(vec![atom_expr(1, "ok")]),
        nil(),
        nil(),
        list(vec![atom_expr(1, "cleanup")]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Try { after_body, .. } => {
            assert_eq!(after_body.len(), 1);
        }
        other => panic!("expected Try, got {other:?}"),
    }
}

#[test]
fn expr_catch() {
    // {'catch', 1, {call, 1, {atom, 1, foo}, []}}
    let call = tuple(vec![
        term_atom("call"),
        small_int(1),
        atom_expr(1, "foo"),
        nil(),
    ]);
    let term = tuple(vec![term_atom("catch"), small_int(1), call]);
    let expr = parse_expr(term).unwrap();
    assert!(matches!(expr, Expr::Catch { .. }));
}

#[test]
fn expr_block() {
    // {'block', 1, [{atom, 1, a}, {atom, 1, b}]}
    let term = tuple(vec![
        term_atom("block"),
        small_int(1),
        list(vec![atom_expr(1, "a"), atom_expr(1, "b")]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Block { body, .. } => {
            assert_eq!(body.len(), 2);
        }
        other => panic!("expected Block, got {other:?}"),
    }
}

#[test]
fn expr_maybe_no_else() {
    // {'maybe', 1, [{atom, 1, ok}]}
    let term = tuple(vec![
        term_atom("maybe"),
        small_int(1),
        list(vec![atom_expr(1, "ok")]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Maybe {
            body, else_clauses, ..
        } => {
            assert_eq!(body.len(), 1);
            assert!(else_clauses.is_empty());
        }
        other => panic!("expected Maybe, got {other:?}"),
    }
}

#[test]
fn expr_maybe_with_else() {
    // {'maybe', 1, [{atom, 1, ok}], {'else', 1, [{clause, 1, [{var, 1, 'E'}], [], [{atom, 1, err}]}]}}
    let else_cl = clause(1, vec![var_expr(1, "E")], vec![], vec![atom_expr(1, "err")]);
    let else_block = tuple(vec![term_atom("else"), small_int(1), list(vec![else_cl])]);
    let term = tuple(vec![
        term_atom("maybe"),
        small_int(1),
        list(vec![atom_expr(1, "ok")]),
        else_block,
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Maybe {
            body, else_clauses, ..
        } => {
            assert_eq!(
                body,
                vec![Expr::Atom {
                    value: "ok".parse().unwrap(),
                    anno: Anno::new(1),
                }],
                "the body is the retained expression"
            );
            assert_eq!(else_clauses.len(), 1);
            assert_eq!(
                else_clauses[0].patterns,
                vec![Expr::Var {
                    name: "E".parse().unwrap(),
                    anno: Anno::new(1),
                }],
                "the else clause keeps its pattern"
            );
            assert_eq!(
                else_clauses[0].body,
                vec![Expr::Atom {
                    value: "err".parse().unwrap(),
                    anno: Anno::new(1),
                }],
                "the else clause keeps its body"
            );
        }
        other => panic!("expected Maybe with else, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Comprehensions
// ---------------------------------------------------------------------------

#[test]
fn expr_lc_single_element() {
    // {lc, 1, {var, 1, 'X'}, [{generate, 1, {var, 1, 'X'}, {nil, 1}}]}
    let qual = tuple(vec![
        term_atom("generate"),
        small_int(1),
        var_expr(1, "X"),
        nil_expr(1),
    ]);
    let term = tuple(vec![
        term_atom("lc"),
        small_int(1),
        var_expr(1, "X"),
        list(vec![qual]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Lc {
            elements,
            qualifiers,
            ..
        } => {
            assert_eq!(elements.len(), 1);
            assert_eq!(qualifiers.len(), 1);
            assert!(matches!(
                &qualifiers[0],
                Qualifier::Generate { strict: false, .. }
            ));
        }
        other => panic!("expected Lc, got {other:?}"),
    }
}

#[test]
fn expr_lc_strict_generator() {
    // {lc, 1, {var, 1, 'X'}, [{generate_strict, 1, {var, 1, 'X'}, {nil, 1}}]}
    let qual = tuple(vec![
        term_atom("generate_strict"),
        small_int(1),
        var_expr(1, "X"),
        nil_expr(1),
    ]);
    let term = tuple(vec![
        term_atom("lc"),
        small_int(1),
        var_expr(1, "X"),
        list(vec![qual]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Lc { qualifiers, .. } => {
            assert!(matches!(
                &qualifiers[0],
                Qualifier::Generate { strict: true, .. }
            ));
        }
        other => panic!("expected Lc, got {other:?}"),
    }
}

#[test]
fn expr_lc_with_filter() {
    // {lc, 1, {var, 1, 'X'}, [{generate, 1, {var, 1, 'X'}, {nil, 1}}, {atom, 1, true}]}
    let qual = tuple(vec![
        term_atom("generate"),
        small_int(1),
        var_expr(1, "X"),
        nil_expr(1),
    ]);
    let filter = atom_expr(1, "true");
    let term = tuple(vec![
        term_atom("lc"),
        small_int(1),
        var_expr(1, "X"),
        list(vec![qual, filter]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Lc { qualifiers, .. } => {
            assert_eq!(qualifiers.len(), 2);
            assert!(matches!(&qualifiers[1], Qualifier::Filter { .. }));
        }
        other => panic!("expected Lc, got {other:?}"),
    }
}

#[test]
fn expr_lc_multi_element_otp29() {
    // {lc, 1, [{var, 1, 'X'}, {var, 1, 'Y'}], [{generate, 1, {var, 1, 'X'}, {nil, 1}}]}
    let qual = tuple(vec![
        term_atom("generate"),
        small_int(1),
        var_expr(1, "X"),
        nil_expr(1),
    ]);
    let elem_list = list(vec![var_expr(1, "X"), var_expr(1, "Y")]);
    let term = tuple(vec![
        term_atom("lc"),
        small_int(1),
        elem_list,
        list(vec![qual]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Lc { elements, .. } => {
            assert_eq!(
                elements,
                vec![
                    Expr::Var {
                        name: "X".parse().unwrap(),
                        anno: Anno::new(1),
                    },
                    Expr::Var {
                        name: "Y".parse().unwrap(),
                        anno: Anno::new(1),
                    },
                ],
                "the multi-value template keeps both projections in order"
            );
        }
        other => panic!("expected Lc (multi-valued), got {other:?}"),
    }
}

#[test]
fn expr_mc_multi_element_otp29() {
    let entry_a = tuple(vec![
        term_atom("map_field_assoc"),
        small_int(1),
        var_expr(1, "K"),
        var_expr(1, "V"),
    ]);
    let entry_b = tuple(vec![
        term_atom("map_field_assoc"),
        small_int(1),
        var_expr(1, "V"),
        var_expr(1, "K"),
    ]);
    let qual_field = tuple(vec![
        term_atom("map_field_exact"),
        small_int(1),
        var_expr(1, "K"),
        var_expr(1, "V"),
    ]);
    let qual = tuple(vec![
        term_atom("m_generate"),
        small_int(1),
        qual_field,
        var_expr(1, "M"),
    ]);
    let term = tuple(vec![
        term_atom("mc"),
        small_int(1),
        list(vec![entry_a, entry_b]),
        list(vec![qual]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Mc {
            entries,
            qualifiers,
            ..
        } => {
            assert_eq!(entries.len(), 2);
            assert_eq!(qualifiers.len(), 1);
        }
        other => panic!("expected Mc (multi-valued), got {other:?}"),
    }
}

#[test]
fn expr_lc_empty_multi_value_list_is_rejected() {
    let term = tuple(vec![term_atom("lc"), small_int(1), nil(), nil()]);
    match parse_expr(term) {
        Err(ParseError::ExpectedNonEmptyList { form: "lc" }) => {}
        other => panic!("expected ExpectedNonEmptyList for lc, got {other:?}"),
    }
}

#[test]
fn expr_mc_empty_multi_value_list_is_rejected() {
    let term = tuple(vec![term_atom("mc"), small_int(1), nil(), nil()]);
    match parse_expr(term) {
        Err(ParseError::ExpectedNonEmptyList { form: "mc" }) => {}
        other => panic!("expected ExpectedNonEmptyList for mc, got {other:?}"),
    }
}

#[test]
fn expr_bc() {
    // OTP's grammar restricts a b_generate pattern to the `binary`
    // nonterminal (`lc_expr -> binary '<=' expr` in erl_parse.yrl), so the
    // wire shape is {b_generate, 1, {bin, 1, [...]}, {var, 1, 'Bin'}}.
    let pattern = tuple(vec![
        term_atom("bin"),
        small_int(1),
        list(vec![tuple(vec![
            term_atom("bin_element"),
            small_int(1),
            var_expr(1, "X"),
            term_atom("default"),
            term_atom("default"),
        ])]),
    ]);
    let qual = tuple(vec![
        term_atom("b_generate"),
        small_int(1),
        pattern,
        var_expr(1, "Bin"),
    ]);
    let term = tuple(vec![
        term_atom("bc"),
        small_int(1),
        var_expr(1, "X"),
        list(vec![qual]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Bc {
            element,
            qualifiers,
            ..
        } => {
            assert!(matches!(*element, Expr::Var { .. }));
            assert_eq!(qualifiers.len(), 1);
            let Qualifier::BinGenerate {
                strict: false,
                pattern,
                expr,
                ..
            } = &qualifiers[0]
            else {
                panic!("expected BinGenerate, got {:?}", qualifiers[0]);
            };
            assert!(
                matches!(pattern.as_ref(), Expr::Bin { .. }),
                "the generator pattern is the bin segment node, got {pattern:?}"
            );
            assert!(
                matches!(expr.as_ref(), Expr::Var { name, .. } if name.as_str() == "Bin"),
                "the generator subject is Var(Bin), got {expr:?}"
            );
        }
        other => panic!("expected Bc, got {other:?}"),
    }
}

#[test]
fn expr_bc_strict_generator() {
    // Same producer shape as expr_bc: the strict `<:=` variant keeps the
    // `{bin, ...}` pattern node and flips only the strict flag.
    let pattern = tuple(vec![
        term_atom("bin"),
        small_int(1),
        list(vec![tuple(vec![
            term_atom("bin_element"),
            small_int(1),
            var_expr(1, "X"),
            term_atom("default"),
            term_atom("default"),
        ])]),
    ]);
    let qual = tuple(vec![
        term_atom("b_generate_strict"),
        small_int(1),
        pattern,
        var_expr(1, "Bin"),
    ]);
    let term = tuple(vec![
        term_atom("bc"),
        small_int(1),
        var_expr(1, "X"),
        list(vec![qual]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Bc { qualifiers, .. } => {
            assert!(matches!(
                &qualifiers[0],
                Qualifier::BinGenerate { strict: true, .. }
            ));
        }
        other => panic!("expected Bc with strict generator, got {other:?}"),
    }
}

#[test]
fn expr_mc_single_entry() {
    // {mc, 1, {map_field_assoc, 1, {var, 1, 'K'}, {var, 1, 'V'}}, [{generate, ...}]}
    let entry = tuple(vec![
        term_atom("map_field_assoc"),
        small_int(1),
        var_expr(1, "K"),
        var_expr(1, "V"),
    ]);
    let qual = tuple(vec![
        term_atom("generate"),
        small_int(1),
        var_expr(1, "K"),
        nil_expr(1),
    ]);
    let term = tuple(vec![term_atom("mc"), small_int(1), entry, list(vec![qual])]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Mc {
            entries,
            qualifiers,
            ..
        } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(qualifiers.len(), 1);
        }
        other => panic!("expected Mc, got {other:?}"),
    }
}

#[test]
fn expr_lc_map_generator() {
    // {lc, 1, {var, 1, 'V'}, [{m_generate, 1, {map_field_exact, 1, {var, 1, 'K'}, {var, 1, 'V'}}, {var, 1, 'M'}}]}
    // A map generator inside a LIST comprehension: the container stays `lc`;
    // only the qualifier tag is `m_generate`.
    let map_field = tuple(vec![
        term_atom("map_field_exact"),
        small_int(1),
        var_expr(1, "K"),
        var_expr(1, "V"),
    ]);
    let qual = tuple(vec![
        term_atom("m_generate"),
        small_int(1),
        map_field,
        var_expr(1, "M"),
    ]);
    let term = tuple(vec![
        term_atom("lc"),
        small_int(1),
        var_expr(1, "V"),
        list(vec![qual]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Lc { qualifiers, .. } => {
            assert!(matches!(
                &qualifiers[0],
                Qualifier::MapGenerate { strict: false, .. }
            ));
        }
        other => panic!("expected Lc with MapGenerate, got {other:?}"),
    }
}

#[test]
fn expr_lc_zip_qualifier() {
    // {lc, 1, {var, 1, 'X'}, [{zip, 1, [{generate, ...}, {generate, ...}]}]}
    let qual1 = tuple(vec![
        term_atom("generate"),
        small_int(1),
        var_expr(1, "X"),
        nil_expr(1),
    ]);
    let qual2 = tuple(vec![
        term_atom("generate"),
        small_int(1),
        var_expr(1, "Y"),
        nil_expr(1),
    ]);
    let zip = tuple(vec![
        term_atom("zip"),
        small_int(1),
        list(vec![qual1, qual2]),
    ]);
    let term = tuple(vec![
        term_atom("lc"),
        small_int(1),
        var_expr(1, "X"),
        list(vec![zip]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Lc { qualifiers, .. } => {
            assert!(matches!(&qualifiers[0], Qualifier::Zip { qualifiers: q, .. } if q.len() == 2));
        }
        other => panic!("expected Lc with Zip, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Clause parser
// ---------------------------------------------------------------------------

#[test]
fn parse_clause_no_guard() {
    // {clause, 1, [{var, 1, 'X'}], [], [{var, 1, 'X'}]}
    let term = clause(1, vec![var_expr(1, "X")], vec![], vec![var_expr(1, "X")]);
    let cl = parse_clause(term).unwrap();
    assert_eq!(cl.patterns.len(), 1);
    assert!(cl.guards.is_empty());
    assert_eq!(cl.body.len(), 1);
}

#[test]
fn parse_clause_with_guard() {
    // {clause, 1, [{var, 1, 'X'}], [[{op, 1, '>', {var, 1, 'X'}, {integer, 1, 0}}]], [{var, 1, 'X'}]}
    let guard_test = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom(">"),
        var_expr(1, "X"),
        integer_expr(1, 0),
    ]);
    let guards = list(vec![list(vec![guard_test])]);
    let term = tuple(vec![
        term_atom("clause"),
        small_int(1),
        list(vec![var_expr(1, "X")]),
        guards,
        list(vec![var_expr(1, "X")]),
    ]);
    let cl = parse_clause(term).unwrap();
    assert_eq!(cl.guards.len(), 1);
    assert_eq!(cl.guards[0].len(), 1);
    // The decoded guard expression is the `X > 0` test.
    assert!(matches!(
        &cl.guards[0][0],
        Expr::BinOp { op: BinOpKind::Gt, left, right, .. }
            if matches!(**left, Expr::Var { ref name, .. } if name.as_str() == "X")
                && matches!(**right, Expr::Integer { value: 0, .. })
    ));
}

#[test]
fn parse_clause_keeps_guard_alternative_order() {
    // Two guard alternatives must decode in input order: the first
    // alternative is the `X > 0` test, the second the bare `true` guard.
    let guard_test = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom(">"),
        var_expr(1, "X"),
        integer_expr(1, 0),
    ]);
    let guards = list(vec![
        list(vec![guard_test]),
        list(vec![atom_expr(1, "true")]),
    ]);
    let term = tuple(vec![
        term_atom("clause"),
        small_int(1),
        list(vec![var_expr(1, "X")]),
        guards,
        list(vec![var_expr(1, "X")]),
    ]);
    let cl = parse_clause(term).unwrap();
    assert_eq!(cl.guards.len(), 2);
    assert!(matches!(
        &cl.guards[0][0],
        Expr::BinOp {
            op: BinOpKind::Gt,
            ..
        }
    ));
    assert!(matches!(
        &cl.guards[1][0],
        Expr::Atom { value, .. } if value.as_str() == "true"
    ));
}

#[test]
fn parse_clause_if_shape_empty_patterns() {
    // {clause, 1, [], [[{atom, 1, true}]], [{atom, 1, ok}]}
    let guard = list(vec![list(vec![atom_expr(1, "true")])]);
    let term = tuple(vec![
        term_atom("clause"),
        small_int(1),
        nil(),
        guard,
        list(vec![atom_expr(1, "ok")]),
    ]);
    let cl = parse_clause(term).unwrap();
    assert!(cl.patterns.is_empty());
    assert_eq!(cl.guards.len(), 1);
}

// ---------------------------------------------------------------------------
// Complex nesting: case over a variable subject, call over a lambda
// ---------------------------------------------------------------------------

#[test]
fn complex_case_with_clause() {
    // {'case', 1,
    //   {var, 1, 'X'},
    //   [{clause, 1, [{atom, 1, ok}], [], [{atom, 1, success}]}]}
    let cl = clause(
        1,
        vec![atom_expr(1, "ok")],
        vec![],
        vec![atom_expr(1, "success")],
    );
    let term = tuple(vec![
        term_atom("case"),
        small_int(1),
        var_expr(1, "X"),
        list(vec![cl]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Case {
            subject,
            clauses,
            anno,
        } => {
            assert_eq!(anno, Anno::new(1));
            assert!(matches!(*subject, Expr::Var { ref name, .. } if name.as_str() == "X"));
            assert_eq!(clauses.len(), 1);
            assert_eq!(clauses[0].patterns.len(), 1);
            assert!(matches!(
                clauses[0].patterns[0],
                Expr::Atom { ref value, .. } if value.as_str() == "ok"
            ));
            assert!(clauses[0].guards.is_empty());
            assert_eq!(clauses[0].body.len(), 1);
            assert!(matches!(
                clauses[0].body[0],
                Expr::Atom { ref value, .. } if value.as_str() == "success"
            ));
        }
        other => panic!("expected Case, got {other:?}"),
    }
}

// Deeply nested: call(remote(M, F), [lambda()])
#[test]
fn complex_nested_call() {
    // {call, 1,
    //   {remote, 1, {atom, 1, lists}, {atom, 1, map}},
    //   [{'fun', 1, {clauses, [{clause, 1, [{var, 1, 'X'}], [], [{var, 1, 'X'}]}]}}]}
    let inner_cl = clause(1, vec![var_expr(1, "X")], vec![], vec![var_expr(1, "X")]);
    let lambda_body = tuple(vec![term_atom("clauses"), list(vec![inner_cl])]);
    let lambda = tuple(vec![term_atom("fun"), small_int(1), lambda_body]);
    let remote = tuple(vec![
        term_atom("remote"),
        small_int(1),
        atom_expr(1, "lists"),
        atom_expr(1, "map"),
    ]);
    let term = tuple(vec![
        term_atom("call"),
        small_int(1),
        remote,
        list(vec![lambda]),
    ]);
    let expr = parse_expr(term).unwrap();
    match expr {
        Expr::Call { callee, args, .. } => {
            assert!(matches!(*callee, Expr::Remote { .. }));
            assert_eq!(args.len(), 1);
            assert!(matches!(&args[0], Expr::LambdaFun { .. }));
        }
        other => panic!("expected Call, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Error paths
// ---------------------------------------------------------------------------

#[test]
fn error_unknown_expression_tag() {
    // {blorgh, 1, foo}  -- unknown tag
    let term = tuple(vec![term_atom("blorgh"), small_int(1), term_atom("foo")]);
    match parse_expr(term) {
        Err(ParseError::UnknownExpressionTag { tag }) => {
            assert_eq!(tag.as_str(), "blorgh");
        }
        other => panic!("expected UnknownExpressionTag, got {other:?}"),
    }
}

#[test]
fn error_op_wrong_arity() {
    // {op, 1, '+'}  -- missing operands (only 3 elements instead of 4 or 5)
    let term = tuple(vec![term_atom("op"), small_int(1), term_atom("+")]);
    match parse_expr(term) {
        Err(ParseError::WrongArity {
            expected: 4,
            expected_alt: Some(5),
            got: 3,
            form: "op",
        }) => {}
        other => panic!("expected WrongArity for op, got {other:?}"),
    }
}

#[test]
fn error_map_wrong_arity_names_both_accepted_widths() {
    // {map, 1}: neither the 3-element construction nor the 4-element
    // update shape. The diagnostic names both accepted widths.
    let term = tuple(vec![term_atom("map"), small_int(1)]);
    match parse_expr(term) {
        Err(ParseError::WrongArity {
            expected: 3,
            expected_alt: Some(4),
            got: 2,
            form: "map",
        }) => {}
        other => panic!("expected WrongArity for map, got {other:?}"),
    }
}

#[test]
fn error_non_tuple_qualifier_reports_expected_tuple() {
    // A qualifier position holding a bare atom: every absform expression
    // is a tagged tuple, so a non-tuple qualifier has no valid shape and
    // surfaces as ExpectedTuple below the nesting limit.
    let term = tuple(vec![
        term_atom("lc"),
        small_int(1),
        var_expr(1, "X"),
        list(vec![term_atom("not_a_qualifier")]),
    ]);
    match parse_expr(term) {
        Err(ParseError::ExpectedTuple { .. }) => {}
        other => panic!("expected ExpectedTuple for non-tuple qualifier, got {other:?}"),
    }
}

#[test]
fn qualifier_depth_limit_takes_precedence_over_the_shape_error() {
    // The qualifier's shape error is raised by parse_expr, which consumes
    // a nesting level before its tag check: at the reader limit a
    // non-tuple qualifier reports NestingTooDeep, one level below the
    // limit it reports ExpectedTuple.
    let lc = tuple(vec![
        term_atom("lc"),
        small_int(1),
        var_expr(1, "X"),
        list(vec![term_atom("not_a_qualifier")]),
    ]);
    let limit = erly_syntax::MAX_NESTING_DEPTH;
    let wrap_catch = |inner: Term| tuple(vec![term_atom("catch"), small_int(1), inner]);
    // `limit - 1` catch levels put the qualifier's own parse_expr call on
    // the nesting level the limit rejects; one catch fewer leaves it
    // inside the bound.
    let at_limit = (0..limit - 1).fold(lc.clone(), |acc, _| wrap_catch(acc));
    let below_limit = (0..limit - 2).fold(lc, |acc, _| wrap_catch(acc));
    std::thread::Builder::new()
        .stack_size(erly_syntax::READER_STACK_SIZE)
        .spawn(move || {
            match parse_expr(at_limit) {
                Err(ParseError::NestingTooDeep { limit: l }) => assert_eq!(l, limit),
                other => panic!("expected NestingTooDeep at the limit, got {other:?}"),
            }
            match parse_expr(below_limit) {
                Err(ParseError::ExpectedTuple { .. }) => {}
                other => {
                    panic!("expected ExpectedTuple one level below the limit, got {other:?}")
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn error_fun_clauses_body_arity_names_its_own_width() {
    // {'fun', 1, {clauses}}: the clauses body shape requires width 2, and
    // the diagnostic names that shape's own accepted width.
    let term = tuple(vec![
        term_atom("fun"),
        small_int(1),
        tuple(vec![term_atom("clauses")]),
    ]);
    match parse_expr(term) {
        Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: 1,
            form: "clauses",
        }) => {}
        other => panic!("expected WrongArity for clauses fun body, got {other:?}"),
    }
}

#[test]
fn error_fun_function_body_arity_names_both_widths() {
    // {'fun', 1, {function}}: the function body shape admits width 3
    // (fun F/A) and width 4 (fun M:F/A); the diagnostic names both.
    let term = tuple(vec![
        term_atom("fun"),
        small_int(1),
        tuple(vec![term_atom("function")]),
    ]);
    match parse_expr(term) {
        Err(ParseError::WrongArity {
            expected: 3,
            expected_alt: Some(4),
            got: 1,
            form: "function",
        }) => {}
        other => panic!("expected WrongArity for function fun body, got {other:?}"),
    }
}

#[test]
fn error_record_wrong_arity_names_both_accepted_widths() {
    // {record, 1}: neither the 4-element plain shape nor the 5-element
    // with-base shape.
    let term = tuple(vec![term_atom("record"), small_int(1)]);
    match parse_expr(term) {
        Err(ParseError::WrongArity {
            expected: 4,
            expected_alt: Some(5),
            got: 2,
            form: "record",
        }) => {}
        other => panic!("expected WrongArity for record, got {other:?}"),
    }
}

#[test]
fn error_receive_wrong_arity_names_both_accepted_widths() {
    // {receive, 1}: neither the 3-element no-after shape nor the
    // 5-element with-after shape.
    let term = tuple(vec![term_atom("receive"), small_int(1)]);
    match parse_expr(term) {
        Err(ParseError::WrongArity {
            expected: 3,
            expected_alt: Some(5),
            got: 2,
            form: "receive",
        }) => {}
        other => panic!("expected WrongArity for receive, got {other:?}"),
    }
}

#[test]
fn error_maybe_wrong_arity_names_both_accepted_widths() {
    // {maybe, 1}: neither the 3-element no-else shape nor the 4-element
    // with-else shape.
    let term = tuple(vec![term_atom("maybe"), small_int(1)]);
    match parse_expr(term) {
        Err(ParseError::WrongArity {
            expected: 3,
            expected_alt: Some(4),
            got: 2,
            form: "maybe",
        }) => {}
        other => panic!("expected WrongArity for maybe, got {other:?}"),
    }
}

#[test]
fn error_unknown_binary_operator() {
    // {op, 1, 'walrus', {atom, 1, a}, {atom, 1, b}}  -- bad operator atom
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("walrus"),
        atom_expr(1, "a"),
        atom_expr(1, "b"),
    ]);
    match parse_expr(term) {
        Err(ParseError::UnknownExpressionTag { tag }) => {
            assert_eq!(tag.as_str(), "walrus");
        }
        other => panic!("expected UnknownExpressionTag for bad binary op, got {other:?}"),
    }
}

#[test]
fn error_unknown_unary_operator() {
    // {op, 1, 'lol', {atom, 1, a}}  -- bad unary operator
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("lol"),
        atom_expr(1, "a"),
    ]);
    match parse_expr(term) {
        Err(ParseError::UnknownExpressionTag { tag }) => {
            assert_eq!(tag.as_str(), "lol");
        }
        other => panic!("expected UnknownExpressionTag for bad unary op, got {other:?}"),
    }
}

#[test]
fn error_not_a_tuple() {
    // Passing a bare atom instead of a tagged tuple.
    let term = term_atom("not_a_tuple_at_all");
    match parse_expr(term) {
        Err(ParseError::ExpectedTuple { .. }) => {}
        other => panic!("expected ExpectedTuple, got {other:?}"),
    }
}

#[test]
fn error_clause_wrong_arity() {
    // A clause tuple with only 3 elements instead of 5.
    let term = tuple(vec![term_atom("clause"), small_int(1), nil()]);
    match parse_clause(term) {
        Err(ParseError::WrongArity {
            expected: 5,
            expected_alt: None,
            got: 3,
            form: "clause",
        }) => {}
        other => panic!("expected WrongArity for clause, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// All remaining binary operators (coverage)
// ---------------------------------------------------------------------------

macro_rules! binop_test {
    ($name:ident, $atom:expr, $expected:pat) => {
        #[test]
        fn $name() {
            let term = tuple(vec![
                term_atom("op"),
                small_int(1),
                term_atom($atom),
                atom_expr(1, "a"),
                atom_expr(1, "b"),
            ]);
            let expr = parse_expr(term).unwrap();
            assert!(matches!(expr, Expr::BinOp { op: $expected, .. }));
        }
    };
}

binop_test!(binop_sub, "-", BinOpKind::Sub);
binop_test!(binop_mul, "*", BinOpKind::Mul);
binop_test!(binop_div, "/", BinOpKind::Div);
binop_test!(binop_intdiv, "div", BinOpKind::IntDiv);
binop_test!(binop_rem, "rem", BinOpKind::Rem);
binop_test!(binop_band, "band", BinOpKind::Band);
binop_test!(binop_bor, "bor", BinOpKind::Bor);
binop_test!(binop_bxor, "bxor", BinOpKind::Bxor);
binop_test!(binop_bsl, "bsl", BinOpKind::Bsl);
binop_test!(binop_bsr, "bsr", BinOpKind::Bsr);
binop_test!(binop_and, "and", BinOpKind::And);
binop_test!(binop_or, "or", BinOpKind::Or);
binop_test!(binop_xor, "xor", BinOpKind::Xor);
binop_test!(binop_orelse, "orelse", BinOpKind::OrElse);
binop_test!(binop_list_subtract, "--", BinOpKind::ListSubtract);
binop_test!(binop_ne, "/=", BinOpKind::Ne);
binop_test!(binop_le, "=<", BinOpKind::Le);
binop_test!(binop_lt, "<", BinOpKind::Lt);
binop_test!(binop_ge, ">=", BinOpKind::Ge);
binop_test!(binop_gt, ">", BinOpKind::Gt);
binop_test!(binop_exact_ne, "=/=", BinOpKind::ExactNe);
binop_test!(binop_eq, "==", BinOpKind::Eq);

// ---------------------------------------------------------------------------
// Nested discriminators
// ---------------------------------------------------------------------------

#[test]
fn record_init_rejects_wrong_nested_tag() {
    // {record, 1, r, [{map_field_assoc, 1, {atom,1,k}, {atom,1,v}}]}: a
    // payload valid for its own tag must be rejected at the record-field
    // boundary, not silently decoded as a record-field initializer. The
    // pre-fix reader accepted exactly this term as a field named k.
    let field = tuple(vec![
        term_atom("map_field_assoc"),
        small_int(1),
        tuple(vec![term_atom("atom"), small_int(1), term_atom("k")]),
        tuple(vec![term_atom("atom"), small_int(1), term_atom("v")]),
    ]);
    let term = tuple(vec![
        term_atom("record"),
        small_int(1),
        term_atom("r"),
        list(vec![field]),
    ]);
    match parse_expr(term) {
        Err(ParseError::UnknownExpressionTag { tag }) => {
            assert_eq!(tag.as_str(), "map_field_assoc");
        }
        other => panic!("expected UnknownExpressionTag(map_field_assoc), got {other:?}"),
    }
}
