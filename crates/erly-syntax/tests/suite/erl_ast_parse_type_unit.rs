// Per-type-expression unit tests for the erly-erl-ast type parser.
//
// Each test constructs a hand-assembled `Term` matching an absform wire shape
// and asserts the expected `TypeExpr` (or `ParseError`).  No I/O; no compiled
// BEAM bytes.  Real-fixture and oracle suites live in tests/realotp/.
//
// `parse_type_expr`, `parse_function_type`, and `parse_type_constraint` are
// re-exported as `pub #[doc(hidden)]` items under `erly_syntax::erl_ast`
// so integration tests can reach them.

use erly_etf::Term;
use erly_symbols::Atom;
use erly_syntax::erl_ast::{
    Anno, FunctionTypeShape, ListKind, MapEntryKind, ParseError, TypeExpr, TypeRecordName,
};

// ---------------------------------------------------------------------------
// Test helpers  (mirrors parse_expr_unit.rs common module)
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

    /// {var, ANNO, Name}
    pub fn var_type(line: u8, name: &str) -> Term {
        tuple(vec![term_atom("var"), small_int(line), term_atom(name)])
    }

    /// {atom, ANNO, A}
    pub fn atom_type(line: u8, a: &str) -> Term {
        tuple(vec![term_atom("atom"), small_int(line), term_atom(a)])
    }

    /// {integer, ANNO, N}
    pub fn integer_type(line: u8, n: i32) -> Term {
        tuple(vec![term_atom("integer"), small_int(line), int_i32(n)])
    }

    /// {type, ANNO, Name, [Args...]}
    pub fn type_call(line: u8, name: &str, args: Vec<Term>) -> Term {
        tuple(vec![
            term_atom("type"),
            small_int(line),
            term_atom(name),
            list(args),
        ])
    }

    /// {type, ANNO, Name, any}
    pub fn type_call_any(line: u8, name: &str) -> Term {
        tuple(vec![
            term_atom("type"),
            small_int(line),
            term_atom(name),
            term_atom("any"),
        ])
    }

    /// `{remote_type, ANNO, [{atom,_,M}, {atom,_,N}, [Args...]]}`.
    ///
    /// IMPORTANT: M and N are wrapped `{atom, _, _}` expression nodes
    /// on the wire, NOT bare atoms. If you're tempted to bare-atom-ify
    /// them in this helper, the parser is wrong, not the helper -- it
    /// must accept the OTP wire shape, full stop.
    pub fn remote_type(line: u8, module: &str, name: &str, args: Vec<Term>) -> Term {
        let module_node = tuple(vec![term_atom("atom"), small_int(line), term_atom(module)]);
        let name_node = tuple(vec![term_atom("atom"), small_int(line), term_atom(name)]);
        tuple(vec![
            term_atom("remote_type"),
            small_int(line),
            list(vec![module_node, name_node, list(args)]),
        ])
    }

    /// {user_type, ANNO, Name, [Args...]}
    pub fn user_type(line: u8, name: &str, args: Vec<Term>) -> Term {
        tuple(vec![
            term_atom("user_type"),
            small_int(line),
            term_atom(name),
            list(args),
        ])
    }

    /// {type, ANNO, 'fun', Body}
    pub fn fun_type(line: u8, body: Vec<Term>) -> Term {
        tuple(vec![
            term_atom("type"),
            small_int(line),
            term_atom("fun"),
            list(body),
        ])
    }

    /// {type, ANNO, product, [Args...]}
    pub fn product_type(line: u8, args: Vec<Term>) -> Term {
        tuple(vec![
            term_atom("type"),
            small_int(line),
            term_atom("product"),
            list(args),
        ])
    }

    /// {type, ANNO, any}  -- used as the arity-wildcard in fun((...) -> T)
    pub fn type_any(line: u8) -> Term {
        tuple(vec![term_atom("type"), small_int(line), term_atom("any")])
    }

    /// {ann_type, ANNO, [{var, _, V}, T]}
    pub fn ann_type(line: u8, var_name: &str, ty: Term) -> Term {
        tuple(vec![
            term_atom("ann_type"),
            small_int(line),
            list(vec![var_type(line, var_name), ty]),
        ])
    }

    /// {type, ANNO, bounded_fun, [Fun, Constraints]}
    pub fn bounded_fun(line: u8, fun: Term, constraints: Vec<Term>) -> Term {
        tuple(vec![
            term_atom("type"),
            small_int(line),
            term_atom("bounded_fun"),
            list(vec![fun, list(constraints)]),
        ])
    }

    /// {type, ANNO, constraint, [{atom, _, is_subtype}, [Var, Type]]}
    pub fn constraint(line: u8, var: Term, ty: Term) -> Term {
        tuple(vec![
            term_atom("type"),
            small_int(line),
            term_atom("constraint"),
            list(vec![atom_type(line, "is_subtype"), list(vec![var, ty])]),
        ])
    }
}

use common::*;
use erly_syntax::erl_ast::{parse_function_type, parse_type_constraint, parse_type_expr};

// ---------------------------------------------------------------------------
// TypeExpr::Var
// ---------------------------------------------------------------------------

#[test]
fn type_var_basic() {
    let term = var_type(3, "T");
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Var {
            name: Atom::known("T"),
            anno: Anno::new(3),
        }
    );
}

#[test]
fn type_var_underscore() {
    // '_' is a valid type variable name in this representation
    let term = var_type(1, "_");
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Var {
            name: Atom::known("_"),
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::Atom
// ---------------------------------------------------------------------------

#[test]
fn type_atom_basic() {
    let term = atom_type(2, "ok");
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Atom {
            value: Atom::known("ok"),
            anno: Anno::new(2),
        }
    );
}

#[test]
fn type_atom_true() {
    let term = atom_type(5, "true");
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Atom {
            value: Atom::known("true"),
            anno: Anno::new(5),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::Integer
// ---------------------------------------------------------------------------

#[test]
fn type_integer_positive() {
    let term = integer_type(1, 42);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Integer {
            value: 42,
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_integer_negative_direct() {
    // {integer, ANNO, -1} -- negative value stored directly
    let term = tuple(vec![term_atom("integer"), small_int(1), int_i32(-1)]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Integer {
            value: -1,
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_integer_zero() {
    let term = integer_type(1, 0);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Integer {
            value: 0,
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::BigInteger
// ---------------------------------------------------------------------------

#[test]
fn type_big_integer() {
    use erly_etf::{BigInt, Sign};
    // Construct a BigInt for 256 (doesn't fit in u8)
    let big = BigInt {
        sign: Sign::Positive,
        digits: vec![0u8, 1u8], // 0 + 1*256 = 256 in little-endian base-256
    };
    let term = tuple(vec![
        term_atom("integer"),
        small_int(1),
        Term::BigInt(big.clone()),
    ]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::BigInteger {
            value: big,
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// Negated integer via {op, ANNO, '-', {integer, ANNO, N}}
// ---------------------------------------------------------------------------

#[test]
fn type_negated_integer_via_op() {
    let inner = integer_type(1, 5);
    let term = tuple(vec![term_atom("op"), small_int(1), term_atom("-"), inner]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Integer {
            value: -5,
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::Range
// ---------------------------------------------------------------------------

#[test]
fn type_range_basic() {
    let low = integer_type(1, 0);
    let high = integer_type(1, 255);
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("range"),
        list(vec![low, high]),
    ]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Range {
            low: Box::new(TypeExpr::Integer {
                value: 0,
                anno: Anno::new(1),
            }),
            high: Box::new(TypeExpr::Integer {
                value: 255,
                anno: Anno::new(1),
            }),
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::Binary
// ---------------------------------------------------------------------------

#[test]
fn type_binary_spec() {
    // <<_:8, _:_*1>>
    let base = integer_type(1, 8);
    let unit = integer_type(1, 1);
    let term = type_call(1, "binary", vec![base, unit]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Binary {
            base_size: Box::new(TypeExpr::Integer {
                value: 8,
                anno: Anno::new(1),
            }),
            unit: Box::new(TypeExpr::Integer {
                value: 1,
                anno: Anno::new(1),
            }),
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::Union
// ---------------------------------------------------------------------------

#[test]
fn type_union_two_variants() {
    let a = atom_type(1, "ok");
    let b = atom_type(1, "error");
    let term = type_call(1, "union", vec![a, b]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Union {
            variants: vec![
                TypeExpr::Atom {
                    value: Atom::known("ok"),
                    anno: Anno::new(1),
                },
                TypeExpr::Atom {
                    value: Atom::known("error"),
                    anno: Anno::new(1),
                },
            ],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_union_three_variants() {
    let a = atom_type(2, "a");
    let b = atom_type(2, "b");
    let c = atom_type(2, "c");
    let term = type_call(2, "union", vec![a, b, c]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Union {
            variants: vec![
                TypeExpr::Atom {
                    value: Atom::known("a"),
                    anno: Anno::new(2),
                },
                TypeExpr::Atom {
                    value: Atom::known("b"),
                    anno: Anno::new(2),
                },
                TypeExpr::Atom {
                    value: Atom::known("c"),
                    anno: Anno::new(2),
                },
            ],
            anno: Anno::new(2),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::Annotated
// ---------------------------------------------------------------------------

#[test]
fn type_annotated_basic() {
    // T :: integer()
    let ty = type_call(3, "integer", vec![]);
    let term = ann_type(3, "T", ty);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Annotated {
            name: Atom::known("T"),
            body: Box::new(TypeExpr::Call {
                module: None,
                name: Atom::known("integer"),
                args: vec![],
                anno: Anno::new(3),
            }),
            anno: Anno::new(3),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::Tuple
// ---------------------------------------------------------------------------

#[test]
fn type_tuple_two_elements() {
    let a = atom_type(1, "ok");
    let b = type_call(1, "integer", vec![]);
    let term = type_call(1, "tuple", vec![a, b]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Tuple { elements, anno } => {
            assert_eq!(elements.len(), 2);
            assert_eq!(anno, Anno::new(1));
        }
        other => panic!("expected Tuple, got {other:?}"),
    }
}

#[test]
fn type_tuple_empty() {
    let term = type_call(1, "tuple", vec![]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Tuple {
            elements: vec![],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_tuple_any() {
    // {type, ANNO, tuple, any}
    let term = type_call_any(1, "tuple");
    let got = parse_type_expr(&term).unwrap();
    // surfaces as a Call { name: "tuple", args: [] }
    assert_eq!(
        got,
        TypeExpr::Call {
            module: None,
            name: Atom::known("tuple"),
            args: vec![],
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::Map
// ---------------------------------------------------------------------------

#[test]
fn type_map_any() {
    // {type, ANNO, map, any}
    let term = type_call_any(1, "map");
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Call {
            module: None,
            name: Atom::known("map"),
            args: vec![],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_map_assoc_entry() {
    // #{atom() => integer()}
    let key = type_call(1, "atom", vec![]);
    let value = type_call(1, "integer", vec![]);
    let entry = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("map_field_assoc"),
        list(vec![key, value]),
    ]);
    let term = type_call(1, "map", vec![entry]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Map { entries, anno } => {
            assert_eq!(anno, Anno::new(1));
            assert_eq!(entries.len(), 1, "one entry survives");
            assert_eq!(entries[0].kind, MapEntryKind::Assoc);
            assert_eq!(
                entries[0].key,
                TypeExpr::Call {
                    module: None,
                    name: Atom::known("atom"),
                    args: vec![],
                    anno: Anno::new(1),
                },
                "the key keeps its type"
            );
            assert_eq!(
                entries[0].value,
                TypeExpr::Call {
                    module: None,
                    name: Atom::known("integer"),
                    args: vec![],
                    anno: Anno::new(1),
                },
                "the value keeps its type"
            );
            assert_eq!(entries[0].anno, Anno::new(1));
        }
        other => panic!("expected Map, got {other:?}"),
    }
}

#[test]
fn type_map_exact_entry() {
    // #{atom() := integer()}
    let key = type_call(1, "atom", vec![]);
    let value = type_call(1, "integer", vec![]);
    let entry = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("map_field_exact"),
        list(vec![key, value]),
    ]);
    let term = type_call(1, "map", vec![entry]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Map { entries, anno } => {
            assert_eq!(anno, Anno::new(1));
            assert_eq!(entries.len(), 1, "one entry survives");
            assert_eq!(entries[0].kind, MapEntryKind::Exact);
            assert_eq!(
                entries[0].key,
                TypeExpr::Call {
                    module: None,
                    name: Atom::known("atom"),
                    args: vec![],
                    anno: Anno::new(1),
                },
                "the key keeps its type"
            );
            assert_eq!(
                entries[0].value,
                TypeExpr::Call {
                    module: None,
                    name: Atom::known("integer"),
                    args: vec![],
                    anno: Anno::new(1),
                },
                "the value keeps its type"
            );
            assert_eq!(entries[0].anno, Anno::new(1));
        }
        other => panic!("expected Map, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// TypeExpr::Record
// ---------------------------------------------------------------------------

#[test]
fn type_record_no_overrides() {
    // #my_record{} -- OTP wraps the record name in {atom, ANNO, Name}.
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("record"),
        list(vec![atom_type(1, "my_record")]),
    ]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Record {
            name: TypeRecordName::local(Atom::known("my_record")),
            field_overrides: vec![],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_record_empty_parts_is_otp29_builtin_record_type() {
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("record"),
        list(vec![]),
    ]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Call {
            module: None,
            name: Atom::known("record"),
            args: vec![],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_record_with_field_override() {
    // #my_record{field :: integer()}
    // OTP wraps both the record name and field name in {atom, ANNO, Name} nodes.
    let field_type_term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("field_type"),
        list(vec![atom_type(1, "field"), type_call(1, "integer", vec![])]),
    ]);
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("record"),
        list(vec![atom_type(1, "my_record"), field_type_term]),
    ]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Record {
            name,
            field_overrides,
            anno,
        } => {
            assert_eq!(name, TypeRecordName::local(Atom::known("my_record")));
            assert_eq!(field_overrides.len(), 1);
            assert_eq!(field_overrides[0].kind, MapEntryKind::Assoc);
            assert_eq!(anno, Anno::new(1));
        }
        other => panic!("expected Record, got {other:?}"),
    }
}

#[test]
fn type_record_remote_name() {
    let remote_name = tuple(vec![
        term_atom("tuple"),
        small_int(1),
        list(vec![atom_type(1, "m"), atom_type(1, "r")]),
    ]);
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("record"),
        list(vec![remote_name]),
    ]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Record {
            name: TypeRecordName::remote(Atom::known("m"), Atom::known("r")),
            field_overrides: vec![],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_record_wildcard_name_is_rejected() {
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("record"),
        list(vec![Term::Nil]),
    ]);
    let err = parse_type_expr(&term).unwrap_err();
    assert!(matches!(err, ParseError::ExpectedAtom { .. }));
}

// ---------------------------------------------------------------------------
// TypeExpr::List
// ---------------------------------------------------------------------------

#[test]
fn type_list_proper() {
    // [integer()]
    let element = type_call(1, "integer", vec![]);
    let term = type_call(1, "list", vec![element]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::List {
            element,
            list_kind,
            anno,
        } => {
            assert_eq!(list_kind, ListKind::Proper);
            assert_eq!(anno, Anno::new(1));
            // element keeps the constructed type: integer()
            assert_eq!(
                *element,
                TypeExpr::Call {
                    module: None,
                    name: Atom::known("integer"),
                    args: vec![],
                    anno: Anno::new(1),
                },
                "the element keeps its type"
            );
        }
        other => panic!("expected List(Proper), got {other:?}"),
    }
}

#[test]
fn type_list_proper_no_element() {
    // list() with no args -- becomes List { element: any(), kind: Proper }
    let term = type_call(1, "list", vec![]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::List {
            list_kind, anno, ..
        } => {
            assert_eq!(list_kind, ListKind::Proper);
            assert_eq!(anno, Anno::new(1));
        }
        other => panic!("expected List(Proper), got {other:?}"),
    }
}

#[test]
fn type_list_nonempty() {
    // [integer(), ...]
    let element = type_call(1, "integer", vec![]);
    let term = type_call(1, "nonempty_list", vec![element]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::List {
            list_kind, anno, ..
        } => {
            assert_eq!(list_kind, ListKind::Nonempty);
            assert_eq!(anno, Anno::new(1));
        }
        other => panic!("expected List(Nonempty), got {other:?}"),
    }
}

#[test]
fn type_list_nonempty_zero_arity_builtin() {
    // nonempty_list() with an empty argument list is a builtin
    // (`erl_internal:is_type(nonempty_list, 0)`); `erl_parse` emits `[]`
    // args for it, and the element decodes as the unconstrained `any()`
    // like the zero-arity `list()` shape.
    let term = type_call(1, "nonempty_list", vec![]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::List {
            element,
            list_kind,
            anno,
        } => {
            assert_eq!(list_kind, ListKind::Nonempty);
            assert_eq!(anno, Anno::new(1));
            assert_eq!(
                element,
                Box::new(TypeExpr::Call {
                    module: None,
                    name: Atom::known("any"),
                    args: vec![],
                    anno: Anno::new(1),
                }),
                "zero-arity nonempty_list element must be any()"
            );
        }
        other => panic!("expected List(Nonempty), got {other:?}"),
    }
}

#[test]
fn type_constraint_rejects_non_subtype_name() {
    // OTP's builder emits only `is_subtype`; another constraint name is
    // outside the constraint grammar.
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("constraint"),
        list(vec![
            atom_type(1, "is_instance"),
            list(vec![var_type(1, "V"), type_any(1)]),
        ]),
    ]);
    match parse_type_constraint(&term) {
        Err(ParseError::UnknownTypeTag { tag }) => {
            assert_eq!(tag, Atom::known("is_instance"));
        }
        other => panic!("expected UnknownTypeTag(is_instance), got {other:?}"),
    }
}

#[test]
fn type_constraint_rejects_non_var_left_operand() {
    // OTP's builder rejects a left operand that is not a `{var, _, Name}`
    // node ("bad type variable").
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("constraint"),
        list(vec![
            atom_type(1, "is_subtype"),
            list(vec![atom_type(1, "not_a_var"), type_any(1)]),
        ]),
    ]);
    match parse_type_constraint(&term) {
        Err(ParseError::UnknownTypeTag { tag }) => {
            assert_eq!(tag, Atom::known("atom"));
        }
        other => panic!("expected UnknownTypeTag(atom), got {other:?}"),
    }
}

#[test]
fn type_constraint_rejects_wildcard_left_operand() {
    // OTP's builder rejects the wildcard variable as the constraint's
    // left operand ("bad type variable", probed against pinned OTP).
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("constraint"),
        list(vec![
            atom_type(1, "is_subtype"),
            list(vec![var_type(1, "_"), type_any(1)]),
        ]),
    ]);
    match parse_type_constraint(&term) {
        Err(ParseError::UnknownTypeTag { tag }) => {
            assert_eq!(tag, Atom::known("_"));
        }
        other => panic!("expected UnknownTypeTag(_) for the wildcard LHS, got {other:?}"),
    }
}

#[test]
fn type_constraint_rejects_bogus_outer_tag() {
    // The outer node must be tagged `type`: parse_type_constraint is
    // individually reachable, so `{bogus, ...}` cannot ride in on the
    // dispatcher's check.
    let term = tuple(vec![
        term_atom("bogus"),
        small_int(1),
        term_atom("constraint"),
        list(vec![
            atom_type(1, "is_subtype"),
            list(vec![var_type(1, "V"), type_any(1)]),
        ]),
    ]);
    match parse_type_constraint(&term) {
        Err(ParseError::UnknownTypeTag { tag }) => {
            assert_eq!(tag, Atom::known("bogus"));
        }
        other => panic!("expected UnknownTypeTag(bogus), got {other:?}"),
    }
}

#[test]
fn ann_type_pair_rejects_non_var_name_node() {
    // The `{var, ANNO, Name}` element of an `ann_type` pair must carry
    // the `var` tag even though the pair is parsed outside the
    // tag-dispatching entry point.
    let term = tuple(vec![
        term_atom("ann_type"),
        small_int(1),
        list(vec![atom_type(1, "not_a_var"), type_any(1)]),
    ]);
    match parse_type_expr(&term) {
        Err(ParseError::UnknownTypeTag { tag }) => {
            assert_eq!(tag, Atom::known("atom"));
        }
        other => panic!("expected UnknownTypeTag(atom), got {other:?}"),
    }
}

#[test]
fn fixed_fun_rejects_non_type_outer_tag() {
    // A bounded spec's inner fun node reaches the fixed-fun helper
    // without the entry point's own tag dispatch, so the helper must
    // validate the documented `type` tag itself.
    let bogus_fun = tuple(vec![
        term_atom("bogus"),
        small_int(1),
        term_atom("fun"),
        list(vec![product_type(0, vec![]), type_any(1)]),
    ]);
    let term = bounded_fun(1, bogus_fun, vec![]);
    match parse_function_type(&term) {
        Err(ParseError::UnknownTypeTag { tag }) => {
            assert_eq!(tag, Atom::known("bogus"));
        }
        other => panic!("expected UnknownTypeTag(bogus), got {other:?}"),
    }
}

#[test]
fn product_rejects_non_type_outer_tag() {
    // The fun body's product node must be tagged `type`; a differently
    // tagged tuple has no vocabulary in that position.
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("fun"),
        list(vec![
            tuple(vec![
                term_atom("bogus"),
                small_int(0),
                term_atom("product"),
                list(vec![]),
            ]),
            type_any(1),
        ]),
    ]);
    match parse_function_type(&term) {
        Err(ParseError::UnknownTypeTag { tag }) => {
            assert_eq!(tag, Atom::known("bogus"));
        }
        other => panic!("expected UnknownTypeTag(bogus), got {other:?}"),
    }
}

#[test]
fn type_list_maybe_improper() {
    // maybe_improper_list(integer(), atom()) -- a two-parameter type that
    // we surface as TypeExpr::Call so both args are preserved (the earlier
    // ListKind::MaybeImproper shape silently dropped the tail type).
    let element = type_call(1, "integer", vec![]);
    let tail = type_call(1, "atom", vec![]);
    let term = type_call(1, "maybe_improper_list", vec![element, tail]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Call {
            module: None,
            name,
            args,
            anno,
        } => {
            assert_eq!(name.as_str(), "maybe_improper_list");
            assert_eq!(
                args,
                vec![
                    TypeExpr::Call {
                        module: None,
                        name: Atom::known("integer"),
                        args: vec![],
                        anno: Anno::new(1),
                    },
                    TypeExpr::Call {
                        module: None,
                        name: Atom::known("atom"),
                        args: vec![],
                        anno: Anno::new(1),
                    },
                ],
                "element and tail args survive in order"
            );
            assert_eq!(anno, Anno::new(1));
        }
        other => panic!("expected TypeExpr::Call for maybe_improper_list, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// TypeExpr::Call -- nil
// ---------------------------------------------------------------------------

#[test]
fn type_nil() {
    // {type, ANNO, nil, []}
    let term = type_call(1, "nil", vec![]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Call {
            module: None,
            name: Atom::known("nil"),
            args: vec![],
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::Call -- built-in types
// ---------------------------------------------------------------------------

#[test]
fn type_call_pid() {
    let term = type_call(1, "pid", vec![]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Call {
            module: None,
            name: Atom::known("pid"),
            args: vec![],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_call_builtin_any() {
    let term = type_call(1, "any", vec![]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Call {
            module: None,
            name: Atom::known("any"),
            args: vec![],
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_call_with_args() {
    // dict(key_type(), value_type()) -- hypothetical user type
    let k = type_call(1, "atom", vec![]);
    let v = type_call(1, "integer", vec![]);
    let term = user_type(1, "my_dict", vec![k, v]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Call {
            module,
            name,
            args,
            anno,
        } => {
            assert!(module.is_none());
            assert_eq!(name, Atom::known("my_dict"));
            assert_eq!(args.len(), 2);
            assert_eq!(anno, Anno::new(1));
        }
        other => panic!("expected Call, got {other:?}"),
    }
}

#[test]
fn type_call_user_type_no_args() {
    let term = user_type(4, "my_type", vec![]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Call {
            module: None,
            name: Atom::known("my_type"),
            args: vec![],
            anno: Anno::new(4),
        }
    );
}

// ---------------------------------------------------------------------------
// TypeExpr::Call -- remote type
// ---------------------------------------------------------------------------

#[test]
fn type_remote_basic() {
    // lists:list(integer())
    let arg = type_call(1, "integer", vec![]);
    let term = remote_type(1, "lists", "list", vec![arg]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Call {
            module,
            name,
            args,
            anno,
        } => {
            assert_eq!(module, Some(Atom::known("lists")));
            assert_eq!(name, Atom::known("list"));
            assert_eq!(args.len(), 1);
            assert_eq!(anno, Anno::new(1));
        }
        other => panic!("expected Call (remote), got {other:?}"),
    }
}

#[test]
fn type_remote_no_args() {
    let term = remote_type(2, "erlang", "timestamp", vec![]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Call { module, name, .. } => {
            assert_eq!(module, Some(Atom::known("erlang")));
            assert_eq!(name, Atom::known("timestamp"));
        }
        other => panic!("expected Call (remote), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// TypeExpr::Fun  -- all three FunctionTypeShape variants
// ---------------------------------------------------------------------------

#[test]
fn type_fun_any() {
    // fun()
    let term = fun_type(1, vec![]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Fun {
            spec: FunctionTypeShape::Any,
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_fun_any_arity() {
    // fun((...) -> integer())
    let result = type_call(1, "integer", vec![]);
    let term = fun_type(1, vec![type_any(1), result]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Fun { spec, anno } => {
            assert_eq!(anno, Anno::new(1));
            match spec {
                FunctionTypeShape::AnyArity { result } => {
                    assert!(matches!(*result, TypeExpr::Call { .. }));
                }
                other => panic!("expected AnyArity, got {other:?}"),
            }
        }
        other => panic!("expected Fun, got {other:?}"),
    }
}

#[test]
fn type_fun_fixed_one_arg() {
    // fun((integer()) -> atom())
    let arg = type_call(1, "integer", vec![]);
    let result = type_call(1, "atom", vec![]);
    let product = product_type(1, vec![arg]);
    let term = fun_type(1, vec![product, result]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Fun { spec, anno } => {
            assert_eq!(anno, Anno::new(1));
            match spec {
                FunctionTypeShape::Fixed { args, result } => {
                    assert_eq!(args.len(), 1);
                    assert!(matches!(*result, TypeExpr::Call { .. }));
                }
                other => panic!("expected Fixed, got {other:?}"),
            }
        }
        other => panic!("expected Fun, got {other:?}"),
    }
}

#[test]
fn type_fun_fixed_no_args() {
    // fun(() -> atom())
    let result = type_call(1, "atom", vec![]);
    let product = product_type(1, vec![]);
    let term = fun_type(1, vec![product, result]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Fun { spec, .. } => match spec {
            FunctionTypeShape::Fixed { args, .. } => {
                assert_eq!(args.len(), 0);
            }
            other => panic!("expected Fixed, got {other:?}"),
        },
        other => panic!("expected Fun, got {other:?}"),
    }
}

#[test]
fn type_fun_fixed_two_args() {
    // fun((integer(), atom()) -> boolean())
    let arg1 = type_call(1, "integer", vec![]);
    let arg2 = type_call(1, "atom", vec![]);
    let result = type_call(1, "boolean", vec![]);
    let product = product_type(1, vec![arg1, arg2]);
    let term = fun_type(1, vec![product, result]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Fun { spec, .. } => match spec {
            FunctionTypeShape::Fixed { args, .. } => {
                assert_eq!(args.len(), 2);
            }
            other => panic!("expected Fixed, got {other:?}"),
        },
        other => panic!("expected Fun, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// FunctionType -- parse_function_type (unbounded)
// ---------------------------------------------------------------------------

#[test]
fn function_type_unbounded() {
    // fun((integer()) -> atom()) -- no constraints
    let arg = type_call(1, "integer", vec![]);
    let result = type_call(1, "atom", vec![]);
    let product = product_type(1, vec![arg]);
    let term = fun_type(1, vec![product, result]);
    let ft = parse_function_type(&term).unwrap();
    assert_eq!(ft.args.len(), 1);
    assert!(matches!(ft.result, TypeExpr::Call { .. }));
    assert!(ft.constraints.is_empty());
    assert_eq!(ft.anno, Anno::new(1));
}

#[test]
fn function_type_no_args_unbounded() {
    // fun(() -> ok)
    let result = atom_type(1, "ok");
    let product = product_type(1, vec![]);
    let term = fun_type(1, vec![product, result]);
    let ft = parse_function_type(&term).unwrap();
    assert_eq!(ft.args.len(), 0);
    assert!(ft.constraints.is_empty());
}

// ---------------------------------------------------------------------------
// FunctionType -- parse_function_type (bounded)
// ---------------------------------------------------------------------------

#[test]
fn function_type_bounded_one_constraint() {
    // fun((T) -> T) when T :: integer()
    let t_var = var_type(1, "T");
    let t_var2 = var_type(1, "T");
    let result = var_type(1, "T");
    let int_type = type_call(1, "integer", vec![]);
    let product = product_type(1, vec![t_var]);
    let inner_fun = fun_type(1, vec![product, result]);
    let c = constraint(1, t_var2, int_type);
    let term = bounded_fun(1, inner_fun, vec![c]);
    let ft = parse_function_type(&term).unwrap();
    assert_eq!(ft.args.len(), 1);
    assert_eq!(ft.constraints.len(), 1);
    assert_eq!(ft.constraints[0].name, Atom::known("is_subtype"));
}

#[test]
fn function_type_bounded_two_constraints() {
    // fun((A, B) -> A) when A :: atom(), B :: integer()
    let a_var = var_type(1, "A");
    let b_var = var_type(1, "B");
    let result = var_type(1, "A");
    let atom_t = type_call(1, "atom", vec![]);
    let int_t = type_call(1, "integer", vec![]);
    let product = product_type(1, vec![a_var, b_var]);
    let inner_fun = fun_type(1, vec![product, result]);
    let c1 = constraint(1, var_type(1, "A"), atom_t);
    let c2 = constraint(1, var_type(1, "B"), int_t);
    let term = bounded_fun(1, inner_fun, vec![c1, c2]);
    let ft = parse_function_type(&term).unwrap();
    assert_eq!(ft.args.len(), 2);
    assert_eq!(
        ft.args,
        vec![
            TypeExpr::Var {
                name: Atom::known("A"),
                anno: Anno::new(1),
            },
            TypeExpr::Var {
                name: Atom::known("B"),
                anno: Anno::new(1),
            },
        ],
        "arguments survive in order"
    );
    assert_eq!(ft.constraints.len(), 2);
    assert_eq!(
        ft.constraints[0].args[0],
        TypeExpr::Var {
            name: Atom::known("A"),
            anno: Anno::new(1),
        },
        "first constraint binds A"
    );
    assert_eq!(
        ft.constraints[0].args[1],
        TypeExpr::Call {
            module: None,
            name: Atom::known("atom"),
            args: vec![],
            anno: Anno::new(1),
        },
        "first constraint bounds A to atom()"
    );
    assert_eq!(
        ft.constraints[1].args[0],
        TypeExpr::Var {
            name: Atom::known("B"),
            anno: Anno::new(1),
        },
        "second constraint binds B"
    );
    assert_eq!(
        ft.constraints[1].args[1],
        TypeExpr::Call {
            module: None,
            name: Atom::known("integer"),
            args: vec![],
            anno: Anno::new(1),
        },
        "second constraint bounds B to integer()"
    );
    assert!(
        matches!(&ft.result, TypeExpr::Var { name, .. } if name.as_str() == "A"),
        "the result keeps the constructed type"
    );
}

// ---------------------------------------------------------------------------
// TypeConstraint -- parse_type_constraint
// ---------------------------------------------------------------------------

#[test]
fn type_constraint_is_subtype() {
    let v = var_type(1, "T");
    let ty = type_call(1, "integer", vec![]);
    let term = constraint(1, v, ty);
    let tc = parse_type_constraint(&term).unwrap();
    assert_eq!(tc.name, Atom::known("is_subtype"));
    assert_eq!(tc.args.len(), 2);
    assert!(matches!(&tc.args[0], TypeExpr::Var { .. }));
    assert!(matches!(&tc.args[1], TypeExpr::Call { .. }));
    assert_eq!(tc.anno, Anno::new(1));
}

#[test]
fn type_constraint_var_is_atom() {
    // T :: atom()
    let v = var_type(2, "T");
    let ty = type_call(2, "atom", vec![]);
    let term = constraint(2, v, ty);
    let tc = parse_type_constraint(&term).unwrap();
    assert_eq!(tc.name, Atom::known("is_subtype"));
    assert_eq!(tc.anno, Anno::new(2));
    match &tc.args[0] {
        TypeExpr::Var { name, .. } => assert_eq!(name, &Atom::known("T")),
        other => panic!("expected Var, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Error paths
// ---------------------------------------------------------------------------

#[test]
fn error_unknown_type_tag() {
    // {flibbertigibbet, 1, []} -- not a known type tag
    let term = tuple(vec![term_atom("flibbertigibbet"), small_int(1), nil()]);
    let err = parse_type_expr(&term).unwrap_err();
    assert!(matches!(err, ParseError::UnknownTypeTag { .. }));
}

#[test]
fn error_not_a_tuple() {
    let term = term_atom("not_a_tuple");
    let err = parse_type_expr(&term).unwrap_err();
    assert!(matches!(err, ParseError::ExpectedTuple { .. }));
}

#[test]
fn error_range_wrong_arity() {
    // {type, ANNO, range, [Lo]} -- missing Hi
    let lo = integer_type(1, 0);
    let term = type_call(1, "range", vec![lo]);
    let err = parse_type_expr(&term).unwrap_err();
    assert!(matches!(err, ParseError::WrongArity { .. }));
}

#[test]
fn error_bounded_fun_wrong_body() {
    // bounded_fun with empty body
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("bounded_fun"),
        list(vec![]), // should have 2 elements
    ]);
    let err = parse_function_type(&term).unwrap_err();
    assert!(matches!(err, ParseError::WrongArity { .. }));
}

#[test]
fn error_constraint_wrong_var_type_len() {
    // constraint with [Var] instead of [Var, Type]
    let v = var_type(1, "T");
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("constraint"),
        list(vec![
            atom_type(1, "is_subtype"),
            list(vec![v]), // only 1 element instead of 2
        ]),
    ]);
    let err = parse_type_constraint(&term).unwrap_err();
    assert!(matches!(err, ParseError::WrongArity { .. }));
}

#[test]
fn error_binary_type_wrong_arity() {
    // {type, ANNO, binary, [BaseSize]} -- missing unit
    let base = integer_type(1, 8);
    let term = type_call(1, "binary", vec![base]);
    let err = parse_type_expr(&term).unwrap_err();
    assert!(matches!(err, ParseError::WrongArity { .. }));
}

#[test]
fn error_ann_type_wrong_pair_length() {
    // {ann_type, ANNO, [{var, _, T}]} -- pair has only 1 element instead of 2
    let term = tuple(vec![
        term_atom("ann_type"),
        small_int(1),
        list(vec![var_type(1, "T")]),
    ]);
    let err = parse_type_expr(&term).unwrap_err();
    assert!(matches!(err, ParseError::WrongArity { .. }));
}

#[test]
fn error_remote_type_wrong_components() {
    // {remote_type, ANNO, [{atom,_,m}, {atom,_,n}]}: the components list
    // has only the two tagged atom nodes and is missing the args list, so
    // the width check fires before component validation.
    let module_node = tuple(vec![term_atom("atom"), small_int(1), term_atom("m")]);
    let name_node = tuple(vec![term_atom("atom"), small_int(1), term_atom("n")]);
    let term = tuple(vec![
        term_atom("remote_type"),
        small_int(1),
        list(vec![module_node, name_node]),
    ]);
    match parse_type_expr(&term) {
        Err(ParseError::WrongArity {
            expected: 3,
            got: 2,
            form: "remote_type_components",
            ..
        }) => {}
        other => panic!("expected WrongArity for remote_type components, got {other:?}"),
    }
}

#[test]
fn error_remote_type_bare_component_atoms() {
    // {remote_type, ANNO, [m, n, []]}: bare atoms in the module/name
    // slots. The wire form wraps them as {atom, ANNO, _} expression nodes
    // (see the remote_type helper doc), so a bare atom is a component-shape
    // error, not a valid module name.
    let term = tuple(vec![
        term_atom("remote_type"),
        small_int(1),
        list(vec![term_atom("m"), term_atom("n"), list(vec![])]),
    ]);
    let err = parse_type_expr(&term).unwrap_err();
    assert!(
        matches!(err, ParseError::ExpectedTuple { .. }),
        "a bare component atom must be rejected, got {err:?}"
    );
}

#[test]
fn error_fun_type_bad_body_arity() {
    // fun type with 3-element body list
    let a = type_call(1, "any", vec![]);
    let b = type_call(1, "any", vec![]);
    let c = type_call(1, "any", vec![]);
    let term = fun_type(1, vec![a, b, c]);
    let err = parse_type_expr(&term).unwrap_err();
    assert!(matches!(err, ParseError::WrongArity { .. }));
}

// ---------------------------------------------------------------------------
// A few compound / integration-style tests
// ---------------------------------------------------------------------------

#[test]
fn type_nested_union_in_list() {
    // [ok | error]
    let ok = atom_type(1, "ok");
    let err = atom_type(1, "error");
    let union = type_call(1, "union", vec![ok, err]);
    let term = type_call(1, "list", vec![union]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::List {
            element, list_kind, ..
        } => {
            assert_eq!(list_kind, ListKind::Proper);
            assert!(matches!(*element, TypeExpr::Union { .. }));
        }
        other => panic!("expected List, got {other:?}"),
    }
}

#[test]
fn type_map_two_entries() {
    let key1 = type_call(1, "atom", vec![]);
    let val1 = type_call(1, "integer", vec![]);
    let key2 = atom_type(1, "status");
    let val2 = type_call(1, "boolean", vec![]);
    let entry1 = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("map_field_assoc"),
        list(vec![key1, val1]),
    ]);
    let entry2 = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("map_field_exact"),
        list(vec![key2, val2]),
    ]);
    let term = type_call(1, "map", vec![entry1, entry2]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Map { entries, .. } => {
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].kind, MapEntryKind::Assoc);
            assert_eq!(entries[1].kind, MapEntryKind::Exact);
        }
        other => panic!("expected Map, got {other:?}"),
    }
}

#[test]
fn type_char_as_char() {
    // {char, ANNO, 65} -- '$A' in a type position.
    // The parser now produces TypeExpr::Char, not TypeExpr::Integer,
    // preserving the type-level char/integer distinction.
    let term = tuple(vec![term_atom("char"), small_int(1), small_int(65)]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Char {
            value: 65,
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_record_two_field_overrides() {
    // OTP wraps record name and field names in {atom, ANNO, Name} nodes.
    let f1 = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("field_type"),
        list(vec![atom_type(1, "name"), type_call(1, "atom", vec![])]),
    ]);
    let f2 = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("field_type"),
        list(vec![
            atom_type(1, "age"),
            type_call(1, "non_neg_integer", vec![]),
        ]),
    ]);
    let term = tuple(vec![
        term_atom("type"),
        small_int(1),
        term_atom("record"),
        list(vec![atom_type(1, "person"), f1, f2]),
    ]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::Record {
            name,
            field_overrides,
            ..
        } => {
            assert_eq!(name, TypeRecordName::local(Atom::known("person")));
            assert_eq!(field_overrides.len(), 2);
        }
        other => panic!("expected Record, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// TypeExpr::Char
// ---------------------------------------------------------------------------

#[test]
fn type_char_ascii() {
    // {char, 1, 97} -- '$a' in a type position
    let term = tuple(vec![term_atom("char"), small_int(1), small_int(97)]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Char {
            value: 97,
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_char_zero() {
    // {char, 1, 0} -- '$\000' (null byte)
    let term = tuple(vec![term_atom("char"), small_int(1), small_int(0)]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Char {
            value: 0,
            anno: Anno::new(1),
        }
    );
}

#[test]
fn type_char_negative_rejected() {
    // Negative char codes are invalid; parse_type_char must surface
    // BadIntegerWidth, matching the behaviour of parse_char_expr.
    let term = tuple(vec![term_atom("char"), small_int(1), int_i32(-1)]);
    match parse_type_expr(&term) {
        Err(ParseError::BadIntegerWidth { .. }) => {}
        other => panic!("expected BadIntegerWidth for negative char, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Binary compile-time integer op folding in type positions
// ---------------------------------------------------------------------------

mod binary_op_helpers {
    use erly_etf::{BigInt, Sign};

    /// Build the BigInt for 2^64 (does not fit i64).
    pub fn bigint_2_pow_64() -> BigInt {
        // 2^64 = 1 followed by 8 zero bytes in little-endian base-256.
        let mut digits = vec![0u8; 9];
        digits[8] = 1;
        BigInt {
            sign: Sign::Positive,
            digits,
        }
    }

    /// Build the BigInt for 2^64 - 1 = 0xFFFFFFFFFFFFFFFF (does not fit i64).
    pub fn bigint_2_pow_64_minus_1() -> BigInt {
        BigInt {
            sign: Sign::Positive,
            digits: vec![0xffu8; 8],
        }
    }

    /// Build the BigInt for 2^n (single high bit), base-256 little-endian.
    /// `2^n` lands in byte `n / 8` at bit `n % 8`. This matches the minimal
    /// canonical digit vector the parser's `to_bytes_le` conversion emits.
    pub fn bigint_2_pow(n: usize) -> BigInt {
        let byte = n / 8;
        let bit = n % 8;
        let mut digits = vec![0u8; byte + 1];
        digits[byte] = 1u8 << bit;
        BigInt {
            sign: Sign::Positive,
            digits,
        }
    }
}

/// `{op, _, 'bsl', {integer,_,1}, {integer,_,64}}` -> BigInteger(2^64).
#[test]
fn type_op_bsl_produces_big_integer() {
    let left = integer_type(1, 1);
    let right = integer_type(1, 64);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("bsl"),
        left,
        right,
    ]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::BigInteger { value, anno } => {
            assert_eq!(anno, Anno::new(1));
            assert_eq!(value, binary_op_helpers::bigint_2_pow_64());
        }
        other => panic!("expected BigInteger(2^64), got {other:?}"),
    }
}

/// `{op, _, '-', {integer,_,100}, {integer,_,1}}` -> Integer(99).
#[test]
fn type_op_subtract_small_integers() {
    let left = integer_type(1, 100);
    let right = integer_type(1, 1);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("-"),
        left,
        right,
    ]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Integer {
            value: 99,
            anno: Anno::new(1),
        }
    );
}

/// Nested: `{op,_,'-',{op,_,'bsl',{integer,_,1},{integer,_,64}},{integer,_,1}}`
/// mirrors `?MASK(64) = (1 bsl 64) - 1` -> BigInteger(2^64 - 1).
#[test]
fn type_op_nested_mask_64() {
    let inner_left = integer_type(1, 1);
    let inner_right = integer_type(1, 64);
    let bsl_op = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("bsl"),
        inner_left,
        inner_right,
    ]);
    let one = integer_type(1, 1);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("-"),
        bsl_op,
        one,
    ]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::BigInteger { value, anno } => {
            assert_eq!(anno, Anno::new(1));
            assert_eq!(value, binary_op_helpers::bigint_2_pow_64_minus_1());
        }
        other => panic!("expected BigInteger(2^64 - 1), got {other:?}"),
    }
}

/// Erlang `div` truncates toward zero: `7 div 2 = 3`, `-7 div 2 = -3`.
#[test]
fn type_op_div_truncates_toward_zero_positive() {
    let left = integer_type(1, 7);
    let right = integer_type(1, 2);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("div"),
        left,
        right,
    ]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Integer {
            value: 3,
            anno: Anno::new(1),
        }
    );
}

/// `-7 div 2 = -3` in Erlang (truncation toward zero, not floor).
#[test]
fn type_op_div_truncates_toward_zero_negative_dividend() {
    // {op, _, 'div', {op, _, '-', {integer,_,7}}, {integer,_,2}}
    // i.e. (-7) div 2 = -3
    let neg7_inner = integer_type(1, 7);
    let neg7 = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("-"),
        neg7_inner,
    ]);
    let two = integer_type(1, 2);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("div"),
        neg7,
        two,
    ]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Integer {
            value: -3,
            anno: Anno::new(1),
        }
    );
}

/// `7 rem 3 = 1`; `-7 rem 3 = -1` (sign follows dividend).
#[test]
fn type_op_rem_sign_follows_dividend() {
    // (-7) rem 3 = -1
    let neg7_inner = integer_type(1, 7);
    let neg7 = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("-"),
        neg7_inner,
    ]);
    let three = integer_type(1, 3);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("rem"),
        neg7,
        three,
    ]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Integer {
            value: -1,
            anno: Anno::new(1),
        }
    );
}

/// `div` by zero in a compile-time integer operation surfaces
/// `IntegerOverflow { context: "type_op_div_by_zero" }`. The compile-time
/// fold treats the malformed expression as a parse-time failure rather
/// than panicking on `NumBig` division.
#[test]
fn type_integer_div_by_zero_surfaces_integer_overflow() {
    let left = integer_type(1, 42);
    let right = integer_type(1, 0);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("div"),
        left,
        right,
    ]);
    let err = parse_type_expr(&term).unwrap_err();
    match err {
        ParseError::IntegerOverflow { context } => {
            assert_eq!(context, "type_op_div_by_zero");
        }
        other => panic!("expected IntegerOverflow(div_by_zero), got {other:?}"),
    }
}

/// `rem` by zero in a compile-time integer operation surfaces
/// `IntegerOverflow { context: "type_op_rem_by_zero" }`.
#[test]
fn type_integer_rem_by_zero_surfaces_integer_overflow() {
    let left = integer_type(1, 42);
    let right = integer_type(1, 0);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("rem"),
        left,
        right,
    ]);
    let err = parse_type_expr(&term).unwrap_err();
    match err {
        ParseError::IntegerOverflow { context } => {
            assert_eq!(context, "type_op_rem_by_zero");
        }
        other => panic!("expected IntegerOverflow(rem_by_zero), got {other:?}"),
    }
}

/// Non-integer operand (a type variable) still errors with UnknownTypeTag.
#[test]
fn type_op_binary_non_integer_operand_errors() {
    // {op, _, '+', {var, _, 'T'}, {integer, _, 1}} -- T is not an integer literal
    let var_t = var_type(1, "T");
    let one = integer_type(1, 1);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("+"),
        var_t,
        one,
    ]);
    let err = parse_type_expr(&term).unwrap_err();
    assert!(
        matches!(err, ParseError::UnknownTypeTag { .. }),
        "expected UnknownTypeTag, got {err:?}"
    );
}

/// `{op, _, 'bsl', {integer,_,1}, {integer,_,127}}` -> BigInteger(2^127),
/// POSITIVE. The earlier i128-based fold wrapped this into i128::MIN (a
/// negative singleton) -- silent fabricated data on valid input. The
/// arbitrary-precision fold keeps it exact.
#[test]
fn type_op_bsl_127_is_positive_big_integer() {
    let left = integer_type(1, 1);
    let right = integer_type(1, 127);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("bsl"),
        left,
        right,
    ]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::BigInteger { value, anno } => {
            assert_eq!(anno, Anno::new(1));
            assert_eq!(
                value.sign,
                erly_etf::Sign::Positive,
                "2^127 must be positive"
            );
            assert_eq!(value, binary_op_helpers::bigint_2_pow(127));
        }
        other => panic!("expected positive BigInteger(2^127), got {other:?}"),
    }
}

/// `{op, _, 'bsl', {integer,_,1}, {integer,_,200}}` -> BigInteger(2^200),
/// no error. A tool builder's `uint_huge() :: 0..(1 bsl 200)` must fold to
/// a faithful big integer rather than overflow-error or wrap.
#[test]
fn type_op_bsl_200_no_overflow() {
    let left = integer_type(1, 1);
    let right = integer_type(1, 200);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("bsl"),
        left,
        right,
    ]);
    let got = parse_type_expr(&term).unwrap();
    match got {
        TypeExpr::BigInteger { value, anno } => {
            assert_eq!(anno, Anno::new(1));
            assert_eq!(value.sign, erly_etf::Sign::Positive);
            assert_eq!(value, binary_op_helpers::bigint_2_pow(200));
        }
        other => panic!("expected BigInteger(2^200), got {other:?}"),
    }
}

/// Negative shift count reverses direction: `64 bsl -4 == 64 bsr 4 == 4`.
/// The right operand is a unary-negated integer (`{op,_,'-',{integer,_,4}}`).
#[test]
fn type_op_bsl_negative_count_reverses() {
    let left = integer_type(1, 64);
    let four = integer_type(1, 4);
    let neg4 = tuple(vec![term_atom("op"), small_int(1), term_atom("-"), four]);
    let term = tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom("bsl"),
        left,
        neg4,
    ]);
    let got = parse_type_expr(&term).unwrap();
    assert_eq!(
        got,
        TypeExpr::Integer {
            value: 4,
            anno: Anno::new(1),
        }
    );
}

// ---------------------------------------------------------------------------
// Constant folding the way erl_eval:partial_eval/1 does
// ---------------------------------------------------------------------------
//
// Expected values are `erl_eval:partial_eval/1` results on the pinned OTP:
//   bnot 7 -> -8, + 7 -> 7, + $a -> 97, bnot $a -> -98, $a + 1 -> 98,
//   -5 bsr (1 bsl 130) -> -1, 1 bsl 4194240 -> unevaluated (system_limit).

fn char_type(value: u32) -> Term {
    tuple(vec![
        term_atom("char"),
        small_int(1),
        Term::Integer(i32::try_from(value).unwrap()),
    ])
}

fn unary(op: &str, operand: Term) -> Term {
    tuple(vec![term_atom("op"), small_int(1), term_atom(op), operand])
}

fn binary(op: &str, left: Term, right: Term) -> Term {
    tuple(vec![
        term_atom("op"),
        small_int(1),
        term_atom(op),
        left,
        right,
    ])
}

fn folded(term: &Term) -> i64 {
    match parse_type_expr(term).unwrap() {
        TypeExpr::Integer { value, .. } => value,
        other => panic!("expected a folded integer, got {other:?}"),
    }
}

#[test]
fn unary_plus_and_bnot_fold_like_partial_eval() {
    assert_eq!(folded(&unary("bnot", integer_type(1, 7))), -8);
    assert_eq!(folded(&unary("+", integer_type(1, 7))), 7);
    let err = parse_type_expr(&unary("not", integer_type(1, 7))).unwrap_err();
    assert!(matches!(err, ParseError::UnknownTypeTag { .. }), "{err:?}");
}

#[test]
fn character_operands_fold_as_their_codepoints() {
    assert_eq!(folded(&unary("+", char_type(97))), 97);
    assert_eq!(folded(&unary("bnot", char_type(97))), -98);
    assert_eq!(folded(&binary("+", char_type(97), integer_type(1, 1))), 98);
}

#[test]
fn a_shift_count_past_u128_still_saturates() {
    // (1 bsl 130) is 2^130, whose low 128 bits are zero.
    let count = binary("bsl", integer_type(1, 1), integer_type(1, 130));
    assert_eq!(folded(&binary("bsr", integer_type(1, -5), count)), -1);
}

#[test]
fn a_left_shift_past_the_largest_beam_integer_is_rejected() {
    let at_limit = binary("bsl", integer_type(1, 1), integer_type(1, 4_194_239));
    assert!(matches!(
        parse_type_expr(&at_limit).unwrap(),
        TypeExpr::BigInteger { .. }
    ));
    let past_limit = binary("bsl", integer_type(1, 1), integer_type(1, 4_194_240));
    let err = parse_type_expr(&past_limit).unwrap_err();
    assert!(matches!(err, ParseError::IntegerOverflow { .. }), "{err:?}");

    // A count far past any allocation is rejected without attempting it.
    let huge = binary("bsl", integer_type(1, 1), integer_type(1, i32::MAX));
    let err = parse_type_expr(&huge).unwrap_err();
    assert!(matches!(err, ParseError::IntegerOverflow { .. }), "{err:?}");
}

#[test]
fn a_unary_fold_past_the_largest_beam_integer_is_rejected() {
    // bnot (2^4194240 - 1) is -2^4194240, one bit past the limit; pinned
    // erl_eval:partial_eval leaves it unevaluated (system_limit).
    let top = binary("bsl", integer_type(1, 1), integer_type(1, 4_194_239));
    let all_ones = binary("+", binary("-", top.clone(), integer_type(1, 1)), top);
    let err = parse_type_expr(&unary("bnot", all_ones)).unwrap_err();
    assert!(matches!(err, ParseError::IntegerOverflow { .. }), "{err:?}");
}
