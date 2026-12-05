// Snapshot tests for the erly-erl-ast pretty-printer.
//
// Each test constructs a Module or Form value by hand and asserts the
// printed output matches a known expected string.  No I/O; no BEAM bytes;
// no OTP-side reparse (the full oracle round-trip is item 19).
//
// Naming convention: `print_<what>_<shape>`.

use erly_etf::{BigInt, EtfFloat, NativeRecord, Sign, Term};
use erly_symbols::Atom;
use erly_syntax::erl_ast::{
    Anno, BinElement, BinOpKind, BinTypeSpec, Clause, Expr, Form, FunRef, FunctionType,
    FunctionTypeShape, ListKind, MapEntry, MapEntryKind, MapTypeEntry, Module, Qualifier,
    ReceiveAfter, RecordFieldDecl, RecordFieldInit, RecordFieldInitName, RecordName, SpecTarget,
    TypeConstraint, TypeExpr, TypeKind, TypeVar, UnaryOpKind, print_form, print_module,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn a(s: &str) -> Atom {
    s.parse().expect("atom")
}

fn anno() -> Anno {
    Anno::new(1)
}

fn atom_expr(s: &str) -> Expr {
    Expr::Atom {
        value: a(s),
        anno: anno(),
    }
}

fn int_expr(n: i64) -> Expr {
    Expr::Integer {
        value: n,
        anno: anno(),
    }
}

fn var_expr(name: &str) -> Expr {
    Expr::Var {
        name: a(name),
        anno: anno(),
    }
}

fn nil_expr() -> Expr {
    Expr::Nil { anno: anno() }
}

fn simple_module(name: &str, forms: Vec<Form>) -> Module {
    Module {
        name: a(name),
        forms,
    }
}

fn fn_clause(pats: Vec<Expr>, body: Vec<Expr>) -> Clause {
    Clause {
        patterns: pats,
        guards: vec![],
        body,
        anno: anno(),
    }
}

fn fn_clause_guard(pats: Vec<Expr>, guards: Vec<Vec<Expr>>, body: Vec<Expr>) -> Clause {
    Clause {
        patterns: pats,
        guards,
        body,
        anno: anno(),
    }
}

fn type_atom(s: &str) -> TypeExpr {
    TypeExpr::Atom {
        value: a(s),
        anno: anno(),
    }
}

fn type_var(name: &str) -> TypeExpr {
    TypeExpr::Var {
        name: a(name),
        anno: anno(),
    }
}

fn type_call(name: &str, args: Vec<TypeExpr>) -> TypeExpr {
    TypeExpr::Call {
        module: None,
        name: a(name),
        args,
        anno: anno(),
    }
}

// ---------------------------------------------------------------------------
// Form: -module
// ---------------------------------------------------------------------------

#[test]
fn print_module_attribute() {
    let form = Form::Module {
        name: a("foo"),
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-module(foo).\n");
}

#[test]
fn print_module_attribute_quoted() {
    // Atoms that need quoting.
    let form = Form::Module {
        name: a("Foo"),
        anno: anno(),
    };
    assert!(print_form(&form).starts_with("-module('Foo')."));
}

// ---------------------------------------------------------------------------
// Form: -export
// ---------------------------------------------------------------------------

#[test]
fn print_export_empty() {
    let form = Form::Export {
        entries: vec![],
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-export([]).\n");
}

#[test]
fn print_export_one() {
    let form = Form::Export {
        entries: vec![FunRef {
            name: a("foo"),
            arity: 0,
        }],
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-export([foo/0]).\n");
}

#[test]
fn print_export_multiple() {
    let form = Form::Export {
        entries: vec![
            FunRef {
                name: a("f"),
                arity: 0,
            },
            FunRef {
                name: a("g"),
                arity: 2,
            },
        ],
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-export([f/0, g/2]).\n");
}

// ---------------------------------------------------------------------------
// Form: -import
// ---------------------------------------------------------------------------

#[test]
fn print_import_form() {
    let form = Form::Import {
        module: a("lists"),
        entries: vec![FunRef {
            name: a("map"),
            arity: 2,
        }],
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-import(lists, [map/2]).\n");
}

#[test]
fn print_import_record_form() {
    let form = Form::ImportRecord {
        module: a("m"),
        entries: vec![a("r"), a("s")],
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-import_record(m, [r, s]).\n");
}

#[test]
fn print_export_record_form() {
    let form = Form::ExportRecord {
        entries: vec![a("r"), a("s")],
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-export_record([r, s]).\n");
}

// ---------------------------------------------------------------------------
// Form: -file
// ---------------------------------------------------------------------------

#[test]
fn print_file_form() {
    let form = Form::File {
        path: "foo.erl".to_owned(),
        line: 1,
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-file(\"foo.erl\", 1).\n");
}

// ---------------------------------------------------------------------------
// Form: -behaviour / -behavior
// ---------------------------------------------------------------------------

#[test]
fn print_behaviour_british() {
    let form = Form::Behaviour {
        name: a("gen_server"),
        attribute_atom: a("behaviour"),
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-behaviour(gen_server).\n");
}

#[test]
fn print_behaviour_american() {
    let form = Form::Behaviour {
        name: a("gen_server"),
        attribute_atom: a("behavior"),
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-behavior(gen_server).\n");
}

// ---------------------------------------------------------------------------
// Form: -compile
// ---------------------------------------------------------------------------

#[test]
fn print_compile_form() {
    let form = Form::Compile {
        options: Term::List {
            elements: vec![Term::Atom(a("debug_info"))],
            tail: Box::new(Term::Nil),
        },
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-compile([debug_info]).\n");
}

// ---------------------------------------------------------------------------
// Form: -record
// ---------------------------------------------------------------------------

#[test]
fn print_record_no_fields() {
    let form = Form::Record {
        name: a("point"),
        fields: vec![],
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-record(point, {}).\n");
}

#[test]
fn print_record_with_fields() {
    let form = Form::Record {
        name: a("point"),
        fields: vec![
            RecordFieldDecl {
                name: a("x"),
                default: None,
                field_type: None,
                anno: anno(),
            },
            RecordFieldDecl {
                name: a("y"),
                default: Some(RecordFieldInit {
                    name: RecordFieldInitName::Named(a("y")),
                    value: int_expr(0),
                    anno: anno(),
                }),
                field_type: None,
                anno: anno(),
            },
        ],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("-record(point, {"), "got: {out}");
    assert!(out.contains("x"), "got: {out}");
    assert!(out.contains("y = 0"), "got: {out}");
}

#[test]
fn print_record_field_with_type() {
    let form = Form::Record {
        name: a("rec"),
        fields: vec![RecordFieldDecl {
            name: a("val"),
            default: None,
            field_type: Some(type_call("integer", vec![])),
            anno: anno(),
        }],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("val :: integer()"), "got: {out}");
}

#[test]
fn print_native_record_uses_otp29_syntax() {
    let form = Form::NativeRecord {
        name: a("point"),
        fields: vec![RecordFieldDecl {
            name: a("x"),
            default: None,
            field_type: Some(type_call("integer", vec![])),
            anno: anno(),
        }],
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-record #point{x :: integer()}.\n");
}

/// Term::NativeRecord in an attribute value position must render in the
/// OTP-canonical `#Module:Name{field = Value,...}` shape, matching
/// `io_lib.erl:write_record/4`.  The old fabricated `records:create(...)`
/// call is not valid Erlang and breaks the round-trip contract.
#[test]
fn print_term_native_record_otp_canonical() {
    let rec = Term::native_record(NativeRecord {
        module: "m".parse().unwrap(),
        name: "r".parse().unwrap(),
        is_exported: false,
        fields: vec![
            ("x".parse().unwrap(), Term::SmallInteger(1)),
            ("y".parse().unwrap(), Term::SmallInteger(2)),
        ],
    });
    let form = Form::WildAttribute {
        name: a("meta"),
        value: rec,
        anno: anno(),
    };
    // OTP io_lib renders: #m:r{x = 1,y = 2}
    assert_eq!(print_form(&form), "-meta(#m:r{x = 1,y = 2}).\n");
}

/// Round-trip stability: print -> assert shape is stable (structural
/// equality property -- not byte equality).  A NativeRecord with no
/// fields rounds-trips to the same structural representation.
#[test]
fn print_term_native_record_empty_fields() {
    let rec = Term::native_record(NativeRecord {
        module: "mymod".parse().unwrap(),
        name: "state".parse().unwrap(),
        is_exported: true,
        fields: vec![],
    });
    let form = Form::WildAttribute {
        name: a("debug"),
        value: rec,
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-debug(#mymod:state{}).\n");
}

// ---------------------------------------------------------------------------
// Form: -type / -opaque
// ---------------------------------------------------------------------------

#[test]
fn print_type_alias_no_params() {
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("mytype"),
        params: vec![],
        body: type_call("integer", vec![]),
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-type mytype() :: integer().\n");
}

#[test]
fn print_union_annotated_member_is_grouped() {
    // `|` outranks `::` on re-parse, so an ungrouped annotation consumes
    // the following union into its body: the flat `1 | V :: 2 | 3`
    // re-parses as two members with `2 | 3` inside the annotation, while
    // the grouped `1 | (V :: 2) | 3` re-parses as three union members.
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("u"),
        params: vec![],
        body: TypeExpr::Union {
            variants: vec![
                TypeExpr::Integer {
                    value: 1,
                    anno: anno(),
                },
                TypeExpr::Annotated {
                    name: a("V"),
                    body: Box::new(TypeExpr::Integer {
                        value: 2,
                        anno: anno(),
                    }),
                    anno: anno(),
                },
                TypeExpr::Integer {
                    value: 3,
                    anno: anno(),
                },
            ],
            anno: anno(),
        },
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-type u() :: 1 | (V :: 2) | 3.\n");
}

#[test]
fn print_type_alias_with_params() {
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("pair"),
        params: vec![TypeVar { name: a("A") }, TypeVar { name: a("B") }],
        body: TypeExpr::Tuple {
            elements: vec![type_var("A"), type_var("B")],
            anno: anno(),
        },
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("-type pair(A, B) :: {A, B}."), "got: {out}");
}

#[test]
fn print_opaque_type() {
    let form = Form::Type {
        kind: TypeKind::Opaque,
        name: a("token"),
        params: vec![],
        body: type_call("integer", vec![]),
        anno: anno(),
    };
    assert!(print_form(&form).starts_with("-opaque token()"));
}

#[test]
fn print_nominal_type() {
    // OTP 28+: -nominal pretty-prints with the same shape as -type / -opaque,
    // distinguished by the attribute keyword.
    let form = Form::Type {
        kind: TypeKind::Nominal,
        name: a("user_id"),
        params: vec![],
        body: type_call("integer", vec![]),
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-nominal user_id() :: integer().\n");
}

// ---------------------------------------------------------------------------
// Form: -spec
// ---------------------------------------------------------------------------

#[test]
fn print_spec_local_simple() {
    let form = Form::Spec {
        target: SpecTarget::Local,
        name: a("foo"),
        arity: 0,
        clauses: vec![FunctionType {
            args: vec![],
            result: type_atom("ok"),
            constraints: vec![],
            anno: anno(),
        }],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("-spec foo() -> ok."), "got: {out}");
}

#[test]
fn print_spec_with_args() {
    let form = Form::Spec {
        target: SpecTarget::Local,
        name: a("add"),
        arity: 2,
        clauses: vec![FunctionType {
            args: vec![type_call("integer", vec![]), type_call("integer", vec![])],
            result: type_call("integer", vec![]),
            constraints: vec![],
            anno: anno(),
        }],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(
        out.contains("-spec add(integer(), integer()) -> integer()."),
        "got: {out}"
    );
}

#[test]
fn print_spec_remote() {
    let form = Form::Spec {
        target: SpecTarget::Remote { module: a("lists") },
        name: a("map"),
        arity: 2,
        clauses: vec![FunctionType {
            args: vec![type_call("any", vec![]), type_call("list", vec![])],
            result: type_call("list", vec![]),
            constraints: vec![],
            anno: anno(),
        }],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("-spec lists:map("), "got: {out}");
}

/// Multiple spec clauses are one named declaration with `;`-separated
/// bare signatures. The named target is consumed once by the grammar
/// (`erl_parse.yrl` `type_spec -> spec_fun type_sigs`), so repeating it
/// before a continuation is a syntax error on reparse.
#[test]
fn print_spec_multi_clause_bare_continuations() {
    let form = Form::Spec {
        target: SpecTarget::Local,
        name: a("f"),
        arity: 1,
        clauses: vec![
            FunctionType {
                args: vec![type_call("integer", vec![])],
                result: type_atom("ok"),
                constraints: vec![],
                anno: anno(),
            },
            FunctionType {
                args: vec![type_call("binary", vec![])],
                result: type_atom("error"),
                constraints: vec![],
                anno: anno(),
            },
        ],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(
        out.contains("-spec f(integer()) -> ok;\n      (binary()) -> error."),
        "got: {out}"
    );
    // The name appears exactly once, as the declared target.
    assert_eq!(out.matches("f(").count(), 1, "got: {out}");
}

#[test]
fn print_callback_form() {
    let form = Form::Spec {
        target: SpecTarget::Callback,
        name: a("init"),
        arity: 1,
        clauses: vec![FunctionType {
            args: vec![type_call("any", vec![])],
            result: type_call("ok", vec![]),
            constraints: vec![],
            anno: anno(),
        }],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.starts_with("-callback init("), "got: {out}");
}

#[test]
fn print_spec_with_constraint() {
    let form = Form::Spec {
        target: SpecTarget::Local,
        name: a("id"),
        arity: 1,
        clauses: vec![FunctionType {
            args: vec![type_var("X")],
            result: type_var("X"),
            constraints: vec![TypeConstraint {
                name: a("is_subtype"),
                args: vec![type_var("X"), type_call("integer", vec![])],
                anno: anno(),
            }],
            anno: anno(),
        }],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("when X :: integer()"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Form: function
// ---------------------------------------------------------------------------

#[test]
fn print_function_zero_arity() {
    let form = Form::Function {
        name: a("foo"),
        arity: 0,
        clauses: vec![fn_clause(vec![], vec![atom_expr("ok")])],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.starts_with("foo()"), "got: {out}");
    assert!(out.contains("->"), "got: {out}");
    assert!(out.contains("ok"), "got: {out}");
    assert!(out.ends_with(".\n"), "got: {out}");
}

#[test]
fn print_function_with_args() {
    let form = Form::Function {
        name: a("add"),
        arity: 2,
        clauses: vec![fn_clause(
            vec![var_expr("X"), var_expr("Y")],
            vec![Expr::BinOp {
                op: BinOpKind::Add,
                left: Box::new(var_expr("X")),
                right: Box::new(var_expr("Y")),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("add(X, Y)"), "got: {out}");
    assert!(
        out.contains("X") && out.contains("+") && out.contains("Y"),
        "got: {out}"
    );
}

#[test]
fn print_function_multiple_clauses() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![
            fn_clause(vec![int_expr(0)], vec![atom_expr("zero")]),
            fn_clause(vec![var_expr("_")], vec![atom_expr("nonzero")]),
        ],
        anno: anno(),
    };
    let out = print_form(&form);
    // Must have a semicolon separating clauses, and end with dot.
    assert!(out.contains(";\n"), "got: {out}");
    assert!(out.ends_with(".\n"), "got: {out}");
    assert!(out.contains("f(0)"), "got: {out}");
}

#[test]
fn print_function_with_guard() {
    let form = Form::Function {
        name: a("pos"),
        arity: 1,
        clauses: vec![fn_clause_guard(
            vec![var_expr("X")],
            vec![vec![Expr::BinOp {
                op: BinOpKind::Gt,
                left: Box::new(var_expr("X")),
                right: Box::new(int_expr(0)),
                anno: anno(),
            }]],
            vec![atom_expr("yes")],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("when"), "got: {out}");
    assert!(out.contains("yes"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Form: WildAttribute
// ---------------------------------------------------------------------------

#[test]
fn print_wild_attribute() {
    let form = Form::WildAttribute {
        name: a("vsn"),
        value: Term::Atom(a("1_0_0")),
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-vsn('1_0_0').\n");
}

/// ETF allows `LIST_EXT` with zero elements and a non-nil tail. The naive
/// rendering `[ | foo]` does not lex, so a printed module carrying such a
/// term in an attribute would not recompile. An empty list prepended to X
/// is X, so printing the tail alone is exact.
#[test]
fn print_wild_attribute_improper_list_with_no_elements() {
    let form = Form::WildAttribute {
        name: a("meta"),
        value: Term::List {
            elements: vec![],
            tail: Box::new(Term::Atom(a("foo"))),
        },
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-meta(foo).\n");
}

/// The degenerate `List` with no elements and a nil tail is still the
/// empty list, not the tail printed bare.
#[test]
fn print_wild_attribute_empty_list_with_nil_tail() {
    let form = Form::WildAttribute {
        name: a("meta"),
        value: Term::List {
            elements: vec![],
            tail: Box::new(Term::Nil),
        },
        anno: anno(),
    };
    assert_eq!(print_form(&form), "-meta([]).\n");
}

// ---------------------------------------------------------------------------
// Form: Eof
// ---------------------------------------------------------------------------

#[test]
fn print_eof_produces_nothing() {
    let form = Form::Eof { anno: anno() };
    assert_eq!(print_form(&form), "");
}

// ---------------------------------------------------------------------------
// print_module: full module
// ---------------------------------------------------------------------------

#[test]
fn print_module_simple() {
    let module = simple_module(
        "foo",
        vec![
            Form::Module {
                name: a("foo"),
                anno: anno(),
            },
            Form::Export {
                entries: vec![FunRef {
                    name: a("bar"),
                    arity: 0,
                }],
                anno: anno(),
            },
            Form::Function {
                name: a("bar"),
                arity: 0,
                clauses: vec![fn_clause(vec![], vec![atom_expr("ok")])],
                anno: anno(),
            },
        ],
    );
    let out = print_module(&module);
    assert!(out.contains("-module(foo)."), "got: {out}");
    assert!(out.contains("-export([bar/0])."), "got: {out}");
    assert!(out.contains("bar()"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Expressions: literals
// ---------------------------------------------------------------------------

#[test]
fn print_expr_integer() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(vec![], vec![int_expr(42)])],
        anno: anno(),
    };
    assert!(print_form(&form).contains("42"));
}

#[test]
fn print_expr_negative_integer() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(vec![], vec![int_expr(-7)])],
        anno: anno(),
    };
    assert!(print_form(&form).contains("-7"));
}

#[test]
fn print_expr_float() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Float {
                value: EtfFloat::try_from(2.5_f64).unwrap(),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("2.5"), "got: {out}");
}

#[test]
fn print_expr_float_always_carries_a_decimal_point() {
    // Rust's Display for f64 renders 1.0 as "1" and 1e16 as
    // "10000000000000000"; erl_scan reads both as integer tokens, so
    // the printer has to put the decimal point back. The end-to-end
    // proof is `float_literals_round_trip` in round_trip_realotp.rs;
    // this pins the rendering without needing the BEAM toolchain.
    for (value, expected) in [
        (1.0_f64, "1.0"),
        (-2.0, "-2.0"),
        (0.0, "0.0"),
        (1e16, "10000000000000000.0"),
        (1e-10, "0.0000000001"),
        (3.5, "3.5"),
    ] {
        let form = Form::Function {
            name: a("f"),
            arity: 0,
            clauses: vec![fn_clause(
                vec![],
                vec![Expr::Float {
                    value: EtfFloat::try_from(value).unwrap(),
                    anno: anno(),
                }],
            )],
            anno: anno(),
        };
        let out = print_form(&form);
        assert!(
            out.contains(expected),
            "{value:?} should render as {expected}, got: {out}"
        );
    }
}

#[test]
fn print_term_float_always_carries_a_decimal_point() {
    // Same rule on the raw-Term path, used for -compile options and
    // wild attribute values.
    for (value, expected) in [(1.0_f64, "1.0"), (-2.0, "-2.0"), (3.5, "3.5")] {
        let form = Form::WildAttribute {
            name: a("some_attr"),
            value: Term::Float(EtfFloat::try_from(value).unwrap()),
            anno: anno(),
        };
        let out = print_form(&form);
        assert!(
            out.contains(expected),
            "{value:?} should render as {expected}, got: {out}"
        );
    }
}

#[test]
fn print_expr_atom() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(vec![], vec![atom_expr("hello")])],
        anno: anno(),
    };
    assert!(print_form(&form).contains("hello"));
}

#[test]
fn print_expr_atom_reserved_keyword() {
    // 'if' is a reserved keyword -- must be quoted.
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(vec![], vec![atom_expr("if")])],
        anno: anno(),
    };
    assert!(print_form(&form).contains("'if'"));
}

#[test]
fn print_expr_string() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::String {
                value: vec![104, 105], // "hi"
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("\"hi\""), "got: {out}");
}

#[test]
fn print_expr_char_as_integer() {
    // Chars are emitted as integers per the equivalence relation.
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Char {
                value: 65,
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("65"), "got: {out}");
}

#[test]
fn print_expr_biginteger() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::BigInteger {
                value: BigInt {
                    sign: Sign::Positive,
                    // 256 = 0x01 0x00 (little-endian)
                    digits: vec![0, 1],
                },
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("256"), "got: {out}");
}

#[test]
fn print_expr_very_large_negative_biginteger() {
    let mut digits = vec![0u8; 512];
    digits.push(1);
    let expected = format!("-{}", num_bigint::BigUint::from_bytes_le(&digits));
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::BigInteger {
                value: BigInt {
                    sign: Sign::Negative,
                    digits,
                },
                anno: anno(),
            }],
        )],
        anno: anno(),
    };

    assert!(print_form(&form).contains(&expected));
}

// ---------------------------------------------------------------------------
// Expressions: structural
// ---------------------------------------------------------------------------

#[test]
fn print_expr_nil() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(vec![], vec![nil_expr()])],
        anno: anno(),
    };
    assert!(print_form(&form).contains("[]"));
}

#[test]
fn print_expr_tuple() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Tuple {
                elements: vec![int_expr(1), int_expr(2)],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("{1, 2}"), "got: {out}");
}

#[test]
fn print_expr_cons_list() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Cons {
                head: Box::new(int_expr(1)),
                tail: Box::new(Expr::Cons {
                    head: Box::new(int_expr(2)),
                    tail: Box::new(nil_expr()),
                    anno: anno(),
                }),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("[1, 2]"), "got: {out}");
}

#[test]
fn print_expr_map() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Map {
                entries: vec![MapEntry {
                    kind: MapEntryKind::Assoc,
                    key: atom_expr("key"),
                    value: int_expr(42),
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("#{key => 42}"), "got: {out}");
}

#[test]
fn print_expr_bin() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Bin {
                elements: vec![BinElement {
                    value: Box::new(var_expr("X")),
                    size: Some(Box::new(int_expr(8))),
                    type_specs: vec![BinTypeSpec::Type { name: a("integer") }],
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("<<"), "got: {out}");
    assert!(out.contains("X:8/integer"), "got: {out}");
    assert!(out.contains(">>"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Expressions: operators
// ---------------------------------------------------------------------------

#[test]
fn print_expr_binop_add() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::BinOp {
                op: BinOpKind::Add,
                left: Box::new(int_expr(1)),
                right: Box::new(int_expr(2)),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("+"), "got: {out}");
    assert!(out.contains("1"), "got: {out}");
    assert!(out.contains("2"), "got: {out}");
}

#[test]
fn print_expr_unary_minus() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::UnaryOp {
                op: UnaryOpKind::Minus,
                operand: Box::new(var_expr("X")),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("-"), "got: {out}");
    assert!(out.contains("X"), "got: {out}");
}

#[test]
fn print_expr_send_operator() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::BinOp {
                op: BinOpKind::Send,
                left: Box::new(var_expr("Pid")),
                right: Box::new(atom_expr("msg")),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("!"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Expressions: calls
// ---------------------------------------------------------------------------

#[test]
fn print_expr_local_call() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Call {
                callee: Box::new(atom_expr("g")),
                args: vec![int_expr(1)],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("g(1)"), "got: {out}");
}

#[test]
fn print_expr_remote_call() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Call {
                callee: Box::new(Expr::Remote {
                    module: Box::new(atom_expr("lists")),
                    function: Box::new(atom_expr("map")),
                    anno: anno(),
                }),
                args: vec![var_expr("F"), var_expr("L")],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("lists:map(F, L)"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Expressions: funs
// ---------------------------------------------------------------------------

#[test]
fn print_expr_local_fun_ref() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::LocalFun {
                module: None,
                name: Box::new(atom_expr("foo")),
                arity: Box::new(int_expr(1)),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("fun foo/1"), "got: {out}");
}

#[test]
fn print_expr_remote_fun_ref() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::LocalFun {
                module: Some(Box::new(atom_expr("lists"))),
                name: Box::new(atom_expr("map")),
                arity: Box::new(int_expr(2)),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("fun lists:map/2"), "got: {out}");
}

#[test]
fn print_expr_variable_module_fun_ref() {
    // `fun Mod:handle_call/3` -- variable in module position.
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::LocalFun {
                module: Some(Box::new(var_expr("Mod"))),
                name: Box::new(atom_expr("handle_call")),
                arity: Box::new(int_expr(3)),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("fun Mod:handle_call/3"), "got: {out}");
}

#[test]
fn print_expr_lambda_fun() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::LambdaFun {
                clauses: vec![fn_clause(vec![var_expr("X")], vec![var_expr("X")])],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("fun"), "got: {out}");
    assert!(out.contains("end"), "got: {out}");
    assert!(out.contains("->"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Expressions: control flow
// ---------------------------------------------------------------------------

#[test]
fn print_expr_case() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("X")],
            vec![Expr::Case {
                subject: Box::new(var_expr("X")),
                clauses: vec![
                    Clause {
                        patterns: vec![int_expr(0)],
                        guards: vec![],
                        body: vec![atom_expr("zero")],
                        anno: anno(),
                    },
                    Clause {
                        patterns: vec![var_expr("_")],
                        guards: vec![],
                        body: vec![atom_expr("other")],
                        anno: anno(),
                    },
                ],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("case X of"), "got: {out}");
    assert!(out.contains("end"), "got: {out}");
    assert!(out.contains("zero"), "got: {out}");
}

#[test]
fn print_expr_if() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::If {
                clauses: vec![Clause {
                    patterns: vec![],
                    guards: vec![vec![atom_expr("true")]],
                    body: vec![atom_expr("ok")],
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("if"), "got: {out}");
    assert!(out.contains("end"), "got: {out}");
    // `if` clauses are the guard itself; no `when` keyword.
    assert!(!out.contains("when"), "spurious `when` in if clause: {out}");
}

#[test]
fn print_expr_case_multiclause_uses_semicolon_separator() {
    // Round-trip-through-OTP contract requires `;` between case clauses,
    // not `,` or a bare newline. A missing separator caused OTP's
    // `erl_parse` to reject the printed source on multi-clause cases
    // before this assertion was added.
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("X")],
            vec![Expr::Case {
                subject: Box::new(var_expr("X")),
                clauses: vec![
                    Clause {
                        patterns: vec![int_expr(0)],
                        guards: vec![],
                        body: vec![atom_expr("zero")],
                        anno: anno(),
                    },
                    Clause {
                        patterns: vec![int_expr(1)],
                        guards: vec![],
                        body: vec![atom_expr("one")],
                        anno: anno(),
                    },
                    Clause {
                        patterns: vec![var_expr("_")],
                        guards: vec![],
                        body: vec![atom_expr("other")],
                        anno: anno(),
                    },
                ],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    // Two `;` separators between three clauses; the final clause has no
    // trailing `;` (OTP rejects a dangling separator before `end`).
    let semi_count = out.matches(";\n").count();
    assert_eq!(semi_count, 2, "expected 2 `;` separators, got: {out}");
    assert!(!out.contains(";\nend"), "trailing `;` before end: {out}");
}

#[test]
fn print_expr_if_multiclause_uses_semicolon_separator() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("X")],
            vec![Expr::If {
                clauses: vec![
                    Clause {
                        patterns: vec![],
                        guards: vec![vec![Expr::BinOp {
                            op: erly_syntax::erl_ast::BinOpKind::Gt,
                            left: Box::new(var_expr("X")),
                            right: Box::new(int_expr(0)),
                            anno: anno(),
                        }]],
                        body: vec![atom_expr("pos")],
                        anno: anno(),
                    },
                    Clause {
                        patterns: vec![],
                        guards: vec![vec![atom_expr("true")]],
                        body: vec![atom_expr("nonpos")],
                        anno: anno(),
                    },
                ],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    let semi_count = out.matches(";\n").count();
    assert_eq!(
        semi_count, 1,
        "expected 1 `;` between if clauses, got: {out}"
    );
    assert!(
        !out.contains("when"),
        "spurious `when` in if clauses: {out}"
    );
}

#[test]
fn print_expr_receive() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Receive {
                clauses: vec![Clause {
                    patterns: vec![var_expr("Msg")],
                    guards: vec![],
                    body: vec![var_expr("Msg")],
                    anno: anno(),
                }],
                after_clause: None,
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("receive"), "got: {out}");
    assert!(out.contains("end"), "got: {out}");
}

#[test]
fn print_expr_receive_with_after() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Receive {
                clauses: vec![],
                after_clause: Some(ReceiveAfter {
                    timeout: Box::new(int_expr(5000)),
                    body: vec![atom_expr("timeout")],
                    anno: anno(),
                }),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("after"), "got: {out}");
    assert!(out.contains("5000"), "got: {out}");
    assert!(out.contains("timeout"), "got: {out}");
}

#[test]
fn print_expr_try_catch() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Try {
                body: vec![atom_expr("ok")],
                of_clauses: vec![],
                // OTP's grammar wraps every source catch clause pattern in
                // the class/reason/stack envelope tuple.
                catch_clauses: vec![Clause {
                    patterns: vec![Expr::Tuple {
                        elements: vec![atom_expr("throw"), var_expr("_"), var_expr("_")],
                        anno: anno(),
                    }],
                    guards: vec![],
                    body: vec![atom_expr("error")],
                    anno: anno(),
                }],
                after_body: vec![],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("try"), "got: {out}");
    assert!(out.contains("catch"), "got: {out}");
    assert!(out.contains("end"), "got: {out}");
}

#[test]
fn print_expr_catch() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Catch {
                expr: Box::new(atom_expr("ok")),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("catch ok"), "got: {out}");
}

#[test]
fn print_expr_block() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Block {
                body: vec![atom_expr("ok")],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("begin"), "got: {out}");
    assert!(out.contains("end"), "got: {out}");
}

#[test]
fn print_expr_maybe() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Maybe {
                body: vec![atom_expr("ok")],
                else_clauses: vec![],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("maybe"), "got: {out}");
    assert!(out.contains("end"), "got: {out}");
}

#[test]
fn print_expr_maybe_match() {
    // A `?=` match is only a complete source form inside a `maybe` body
    // (erl_parse.yrl: maybe_expr -> 'maybe' maybe_match_exprs 'end'), so the
    // witness nests the MaybeMatch node accordingly.
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Maybe {
                body: vec![Expr::MaybeMatch {
                    pattern: Box::new(var_expr("X")),
                    expr: Box::new(atom_expr("ok")),
                    anno: anno(),
                }],
                else_clauses: vec![],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("maybe"), "got: {out}");
    assert!(out.contains("X ?= ok"), "got: {out}");
    assert!(out.contains("end"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Expressions: comprehensions
// ---------------------------------------------------------------------------

#[test]
fn print_expr_list_comprehension() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("L")],
            vec![Expr::Lc {
                elements: vec![Expr::BinOp {
                    op: BinOpKind::Mul,
                    left: Box::new(var_expr("X")),
                    right: Box::new(int_expr(2)),
                    anno: anno(),
                }],
                qualifiers: vec![Qualifier::Generate {
                    strict: false,
                    pattern: Box::new(var_expr("X")),
                    expr: Box::new(var_expr("L")),
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("||"), "got: {out}");
    assert!(out.contains("<-"), "got: {out}");
    assert!(out.contains("X"), "got: {out}");
}

#[test]
fn print_expr_binary_comprehension() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("B")],
            vec![Expr::Bc {
                element: Box::new(Expr::Bin {
                    elements: vec![BinElement {
                        value: Box::new(var_expr("X")),
                        size: Some(Box::new(int_expr(8))),
                        type_specs: vec![],
                        anno: anno(),
                    }],
                    anno: anno(),
                }),
                qualifiers: vec![Qualifier::BinGenerate {
                    strict: false,
                    // The generator pattern is itself a binary pattern
                    // (erl_parse.yrl:420-421 require `<<...>>` on the left
                    // of `<=`), so it is `<<X:8>>`, not a bare variable.
                    pattern: Box::new(Expr::Bin {
                        elements: vec![BinElement {
                            value: Box::new(var_expr("X")),
                            size: Some(Box::new(int_expr(8))),
                            type_specs: vec![],
                            anno: anno(),
                        }],
                        anno: anno(),
                    }),
                    expr: Box::new(var_expr("B")),
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("<<"), "got: {out}");
    assert!(out.contains("||"), "got: {out}");
    assert!(out.contains("<="), "got: {out}");
}

// ---------------------------------------------------------------------------
// Expressions: records
// ---------------------------------------------------------------------------

#[test]
fn print_expr_record_construction() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Record {
                base: None,
                name: RecordName::local(a("point")),
                fields: vec![
                    RecordFieldInit {
                        name: RecordFieldInitName::Named(a("x")),
                        value: int_expr(1),
                        anno: anno(),
                    },
                    RecordFieldInit {
                        name: RecordFieldInitName::Named(a("y")),
                        value: int_expr(2),
                        anno: anno(),
                    },
                ],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("#point{"), "got: {out}");
    assert!(out.contains("x = 1"), "got: {out}");
    assert!(out.contains("y = 2"), "got: {out}");
}

#[test]
fn print_expr_record_update() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("R")],
            vec![Expr::Record {
                base: Some(Box::new(var_expr("R"))),
                name: RecordName::local(a("point")),
                fields: vec![RecordFieldInit {
                    name: RecordFieldInitName::Named(a("x")),
                    value: int_expr(10),
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("R#point{"), "got: {out}");
    assert!(out.contains("x = 10"), "got: {out}");
}

#[test]
fn print_expr_remote_record_update() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("R")],
            vec![Expr::Record {
                base: Some(Box::new(var_expr("R"))),
                name: RecordName::remote(a("m"), a("point")),
                fields: vec![RecordFieldInit {
                    name: RecordFieldInitName::Named(a("x")),
                    value: int_expr(10),
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("R#m:point{"), "got: {out}");
}

#[test]
fn print_expr_wildcard_record_update() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("R")],
            vec![Expr::Record {
                base: Some(Box::new(var_expr("R"))),
                name: RecordName::Wildcard,
                fields: vec![RecordFieldInit {
                    name: RecordFieldInitName::Named(a("x")),
                    value: int_expr(10),
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("R#_{"), "got: {out}");
}

/// The multi-field wildcard initialiser (`#r{_ = V}`) is a variable in
/// the field-name slot. It must render as the bare `_`, not the quoted
/// atom `'_'` -- a quoted atom names an ordinary (undeclared) field and
/// recompiling the output would fail with `undefined_field`.
#[test]
fn print_expr_multi_field_wildcard_init_stays_unquoted() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("V")],
            vec![Expr::Record {
                base: None,
                name: RecordName::local(a("rec")),
                fields: vec![
                    RecordFieldInit {
                        name: RecordFieldInitName::Named(a("a")),
                        value: var_expr("V"),
                        anno: anno(),
                    },
                    RecordFieldInit {
                        name: RecordFieldInitName::Wildcard,
                        value: atom_expr("none"),
                        anno: anno(),
                    },
                ],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("#rec{a = V, _ = none}"), "got: {out}");
    assert!(!out.contains("'_'"), "wildcard must not quote: {out}");
}

/// A field genuinely named `'_'` (a legal atom field) keeps its quoted
/// rendering, distinct from the wildcard.
#[test]
fn print_expr_named_underscore_field_stays_quoted() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("V")],
            vec![Expr::Record {
                base: None,
                name: RecordName::local(a("rec")),
                fields: vec![RecordFieldInit {
                    name: RecordFieldInitName::Named(a("_")),
                    value: var_expr("V"),
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("#rec{'_' = V}"), "got: {out}");
}

#[test]
fn print_expr_record_field_access() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("R")],
            vec![Expr::RecordFieldAccess {
                base: Box::new(var_expr("R")),
                name: RecordName::local(a("point")),
                field: a("x"),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("R#point.x"), "got: {out}");
}

#[test]
fn print_expr_remote_record_field_access() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("R")],
            vec![Expr::RecordFieldAccess {
                base: Box::new(var_expr("R")),
                name: RecordName::remote(a("m"), a("point")),
                field: a("x"),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("R#m:point.x"), "got: {out}");
}

#[test]
fn print_expr_wildcard_record_field_access() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("R")],
            vec![Expr::RecordFieldAccess {
                base: Box::new(var_expr("R")),
                name: RecordName::Wildcard,
                field: a("x"),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("R#_.x"), "got: {out}");
}

#[test]
fn print_expr_record_index() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::RecordIndex {
                name: a("point"),
                field: a("x"),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("#point.x"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Expressions: match
// ---------------------------------------------------------------------------

#[test]
fn print_expr_match() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Match {
                pattern: Box::new(var_expr("X")),
                expr: Box::new(int_expr(42)),
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("X = 42"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Type expressions
// ---------------------------------------------------------------------------

#[test]
fn print_type_union() {
    let te = TypeExpr::Union {
        variants: vec![type_atom("ok"), type_atom("error")],
        anno: anno(),
    };
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("result"),
        params: vec![],
        body: te,
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("ok | error"), "got: {out}");
}

#[test]
fn print_type_list_proper() {
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("list_of_ints"),
        params: vec![],
        body: TypeExpr::List {
            element: Box::new(type_call("integer", vec![])),
            list_kind: ListKind::Proper,
            anno: anno(),
        },
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("[integer()]"), "got: {out}");
}

#[test]
fn print_type_list_nonempty() {
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("ne_list"),
        params: vec![],
        body: TypeExpr::List {
            element: Box::new(type_call("integer", vec![])),
            list_kind: ListKind::Nonempty,
            anno: anno(),
        },
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("[integer(), ...]"), "got: {out}");
}

#[test]
fn print_type_fun_any() {
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("any_fun"),
        params: vec![],
        body: TypeExpr::Fun {
            spec: FunctionTypeShape::Any,
            anno: anno(),
        },
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("fun()"), "got: {out}");
}

#[test]
fn print_type_fun_fixed() {
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("int_fn"),
        params: vec![],
        body: TypeExpr::Fun {
            spec: FunctionTypeShape::Fixed {
                args: vec![type_call("integer", vec![])],
                result: Box::new(type_call("boolean", vec![])),
            },
            anno: anno(),
        },
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("fun((integer()) -> boolean())"), "got: {out}");
}

#[test]
fn print_type_map() {
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("mymap"),
        params: vec![],
        body: TypeExpr::Map {
            entries: vec![MapTypeEntry {
                kind: MapEntryKind::Assoc,
                key: type_call("atom", vec![]),
                value: type_call("integer", vec![]),
                anno: anno(),
            }],
            anno: anno(),
        },
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("#{atom() => integer()}"), "got: {out}");
}

#[test]
fn print_type_range() {
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("byte_range"),
        params: vec![],
        body: TypeExpr::Range {
            low: Box::new(TypeExpr::Integer {
                value: 0,
                anno: anno(),
            }),
            high: Box::new(TypeExpr::Integer {
                value: 255,
                anno: anno(),
            }),
            anno: anno(),
        },
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("0..255"), "got: {out}");
}

#[test]
fn print_type_annotated() {
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("t"),
        params: vec![TypeVar { name: a("X") }],
        body: TypeExpr::Annotated {
            name: a("X"),
            body: Box::new(type_call("integer", vec![])),
            anno: anno(),
        },
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("X :: integer()"), "got: {out}");
}

#[test]
fn print_type_remote_call() {
    let form = Form::Type {
        kind: TypeKind::Type,
        name: a("t"),
        params: vec![],
        body: TypeExpr::Call {
            module: Some(a("lists")),
            name: a("list"),
            args: vec![type_call("integer", vec![])],
            anno: anno(),
        },
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("lists:list(integer())"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Atom quoting edge cases
// ---------------------------------------------------------------------------

#[test]
fn print_atom_empty_is_quoted() {
    // Empty atom '' must be quoted.
    let form = Form::WildAttribute {
        name: a("vsn"),
        value: Term::Atom(a("")),
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("''"), "got: {out}");
}

#[test]
fn print_atom_uppercase_is_quoted() {
    // 'Foo' starts uppercase -- must be quoted.
    let form = Form::Module {
        name: a("Foo"),
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("'Foo'"), "got: {out}");
}

#[test]
fn print_atom_with_space_is_quoted() {
    let form = Form::WildAttribute {
        name: a("vsn"),
        value: Term::Atom("hello world".parse().unwrap()),
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("'hello world'"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Qualifier: strict generator, map generator
// ---------------------------------------------------------------------------

#[test]
fn print_qualifier_strict_generate() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("L")],
            vec![Expr::Lc {
                elements: vec![var_expr("X")],
                qualifiers: vec![Qualifier::Generate {
                    strict: true,
                    pattern: Box::new(var_expr("X")),
                    expr: Box::new(var_expr("L")),
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("<:-"), "got: {out}");
}

#[test]
fn print_qualifier_filter() {
    let form = Form::Function {
        name: a("f"),
        arity: 1,
        clauses: vec![fn_clause(
            vec![var_expr("L")],
            vec![Expr::Lc {
                elements: vec![var_expr("X")],
                qualifiers: vec![
                    Qualifier::Generate {
                        strict: false,
                        pattern: Box::new(var_expr("X")),
                        expr: Box::new(var_expr("L")),
                        anno: anno(),
                    },
                    Qualifier::Filter {
                        expr: Box::new(Expr::BinOp {
                            op: BinOpKind::Gt,
                            left: Box::new(var_expr("X")),
                            right: Box::new(int_expr(0)),
                            anno: anno(),
                        }),
                        anno: anno(),
                    },
                ],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains("||"), "got: {out}");
    assert!(out.contains("<-"), "got: {out}");
    assert!(out.contains(">"), "got: {out}");
}

// ---------------------------------------------------------------------------
// Map comprehension MapEntryKind: Exact entries must emit `:=`, not `=>`
// ---------------------------------------------------------------------------

#[test]
fn print_mc_exact_entry_emits_walrus() {
    // Snapshot of the printer's rendering of a CONSTRUCTED exact-entry map
    // comprehension node. OTP's parser produces this node from source
    // (erl_parse.yrl:400,439 parse the exact head) and `erl_lint` rejects
    // the form afterwards (`illegal_map_exact_in_comprehension`), so a
    // source containing it never compiles; this pins token rendering for
    // the typed node, not a compiler-accepted source form. The assoc
    // sibling below covers the accepted form.
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Mc {
                entries: vec![MapEntry {
                    kind: MapEntryKind::Exact,
                    key: atom_expr("k"),
                    value: atom_expr("v"),
                    anno: anno(),
                }],
                qualifiers: vec![Qualifier::Filter {
                    expr: Box::new(atom_expr("true")),
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    // Exact entries must use `:=`, not `=>`.
    assert!(
        out.contains(":="),
        "mc exact entry should emit ':=', got: {out}"
    );
    assert!(
        !out.contains("k => v"),
        "mc exact entry must not emit '=>', got: {out}"
    );
}

#[test]
fn print_mc_assoc_entry_emits_arrow() {
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::Mc {
                entries: vec![MapEntry {
                    kind: MapEntryKind::Assoc,
                    key: atom_expr("k"),
                    value: atom_expr("v"),
                    anno: anno(),
                }],
                qualifiers: vec![Qualifier::Filter {
                    expr: Box::new(atom_expr("true")),
                    anno: anno(),
                }],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(
        out.contains("=>"),
        "mc assoc entry should emit '=>', got: {out}"
    );
}

// ---------------------------------------------------------------------------
// String printer: printable ASCII stays in quoted form; control characters
// and non-ASCII fall back to the integer-list representation.
// ---------------------------------------------------------------------------

#[test]
fn print_string_printable_ascii_stays_quoted() {
    // A plain ASCII string with no control chars should stay as "...".
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::String {
                value: vec![b'h' as u32, b'i' as u32],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(
        out.contains("\"hi\""),
        "plain ASCII string should stay quoted, got: {out}"
    );
}

#[test]
fn print_string_escapes_control_and_non_ascii_characters() {
    // A string stays a string literal whatever it contains: a binary
    // segment accepts a string but not an integer list. `erl_scan` reads
    // `\x{0}` and `\x{E9}` back as the codepoints 0 and 233.
    let form = Form::Function {
        name: a("f"),
        arity: 0,
        clauses: vec![fn_clause(
            vec![],
            vec![Expr::String {
                value: vec![0, u32::from('\n'), 0xE9, u32::from('"')],
                anno: anno(),
            }],
        )],
        anno: anno(),
    };
    let out = print_form(&form);
    assert!(out.contains(r#""\x{0}\n\x{E9}\"""#), "got: {out}");
}
