//! Correctness anchor: a curated table of subtyping facts verified
//! against the set-theoretic lattice that `rizer-spec-diff` uses.
//!
//! Every `true` row is a genuine subtype fact; every `false` row is a
//! genuine non-subtype fact. The crate's `compare` chokepoint lowers each
//! `TypeExpr` into a `rizer_types::TypeCtx` via `rizer-spec-lower` and
//! asks the lattice; this table exercises the same lattice predicate
//! directly on hand-built type pairs. If any row flips, the wiring is
//! broken -- investigate, do NOT change the expectation.

use rizer_erl_ast::{Anno, FunctionTypeShape, ListKind, TypeExpr};
use rizer_spec_lower::{TypeCtx, TypeParamScope, lower_type_expr};
use rizer_symbols::Atom;
use rizer_types::is_subtype as lattice_is_subtype;

fn atom(s: &str) -> Atom {
    s.parse().unwrap()
}

fn builtin(name: &str) -> TypeExpr {
    TypeExpr::Call {
        module: None,
        name: atom(name),
        args: vec![],
        anno: Anno::default(),
    }
}

fn builtin1(name: &str, arg: TypeExpr) -> TypeExpr {
    TypeExpr::Call {
        module: None,
        name: atom(name),
        args: vec![arg],
        anno: Anno::default(),
    }
}

fn integer_lit(v: i64) -> TypeExpr {
    TypeExpr::Integer {
        value: v,
        anno: Anno::default(),
    }
}

fn atom_lit(name: &str) -> TypeExpr {
    TypeExpr::Atom {
        value: atom(name),
        anno: Anno::default(),
    }
}

fn range(lo: i64, hi: i64) -> TypeExpr {
    TypeExpr::Range {
        low: Box::new(integer_lit(lo)),
        high: Box::new(integer_lit(hi)),
        anno: Anno::default(),
    }
}

fn list_of(t: TypeExpr) -> TypeExpr {
    TypeExpr::List {
        element: Box::new(t),
        list_kind: ListKind::Proper,
        anno: Anno::default(),
    }
}

fn nonempty_list_of(t: TypeExpr) -> TypeExpr {
    TypeExpr::List {
        element: Box::new(t),
        list_kind: ListKind::Nonempty,
        anno: Anno::default(),
    }
}

fn tuple_of(elems: Vec<TypeExpr>) -> TypeExpr {
    TypeExpr::Tuple {
        elements: elems,
        anno: Anno::default(),
    }
}

fn union_of(variants: Vec<TypeExpr>) -> TypeExpr {
    TypeExpr::Union {
        variants,
        anno: Anno::default(),
    }
}

fn fixed_fun(args: Vec<TypeExpr>, result: TypeExpr) -> TypeExpr {
    TypeExpr::Fun {
        spec: FunctionTypeShape::Fixed {
            args,
            result: Box::new(result),
        },
        anno: Anno::default(),
    }
}

/// Lower `left <: right` via the real lattice (empty shared scope --
/// no type variables in any of the table cases).
fn lattice_subtype(left: &TypeExpr, right: &TypeExpr) -> bool {
    let ctx = TypeCtx::new();
    let scope = TypeParamScope::new();
    let l = lower_type_expr(&ctx, left, &scope);
    let r = lower_type_expr(&ctx, right, &scope);
    lattice_is_subtype(&ctx, l, r)
}

/// Curated table of subtyping pairs verified against the set-theoretic
/// lattice. Each row exercises one rule; the table grows as real upgrade
/// scenarios surface. Every `true` row is a genuine subtype fact; every
/// `false` row is a genuine non-subtype fact. If any row flips, the
/// wiring is broken -- stop and investigate; do NOT change the expectation.
#[test]
fn subtype_table() {
    let cases: Vec<(TypeExpr, TypeExpr, bool, &str)> = vec![
        // Reflexivity
        (builtin("integer"), builtin("integer"), true, "reflexivity"),
        // T <: any()
        (builtin("integer"), builtin("any"), true, "T <: any()"),
        (
            atom_lit("ok"),
            builtin("any"),
            true,
            "atom literal <: any()",
        ),
        // none() <: T
        (
            builtin("none"),
            builtin("integer"),
            true,
            "none() <: integer()",
        ),
        (builtin("none"), atom_lit("ok"), true, "none() <: 'ok'"),
        // non_neg_integer() <: integer()
        (
            builtin("non_neg_integer"),
            builtin("integer"),
            true,
            "non_neg_integer() <: integer()",
        ),
        // pos_integer() <: non_neg_integer() <: integer()
        (
            builtin("pos_integer"),
            builtin("non_neg_integer"),
            true,
            "pos_integer() <: non_neg_integer()",
        ),
        (
            builtin("pos_integer"),
            builtin("integer"),
            true,
            "pos_integer() <: integer() (transitively)",
        ),
        // Reverse direction does not hold
        (
            builtin("integer"),
            builtin("non_neg_integer"),
            false,
            "integer() not <: non_neg_integer()",
        ),
        // binary() <: bitstring()
        (
            builtin("binary"),
            builtin("bitstring"),
            true,
            "binary() <: bitstring()",
        ),
        // [T] <: list()
        (
            list_of(builtin("integer")),
            builtin("list"),
            true,
            "[T] <: list()",
        ),
        // nil() <: list(T)
        (
            builtin("nil"),
            builtin1("list", builtin("integer")),
            true,
            "nil() <: list(T)",
        ),
        // [] (as nil()) <: [T]
        (
            builtin("nil"),
            list_of(builtin("integer")),
            true,
            "[] <: [T]",
        ),
        // List element covariance
        (
            list_of(builtin("non_neg_integer")),
            list_of(builtin("integer")),
            true,
            "[non_neg_integer()] <: [integer()]",
        ),
        // Nonempty list <: proper list (same element)
        (
            nonempty_list_of(builtin("integer")),
            list_of(builtin("integer")),
            true,
            "[T,...] <: [T]",
        ),
        // Proper list NOT <: nonempty list
        (
            list_of(builtin("integer")),
            nonempty_list_of(builtin("integer")),
            false,
            "[T] not <: [T,...]",
        ),
        // Atom literal <: atom()
        (atom_lit("ok"), builtin("atom"), true, "'ok' <: atom()"),
        // Tuple element-wise
        (
            tuple_of(vec![builtin("non_neg_integer"), atom_lit("ok")]),
            tuple_of(vec![builtin("integer"), builtin("atom")]),
            true,
            "{non_neg_integer(), 'ok'} <: {integer(), atom()}",
        ),
        // Tuple arity mismatch
        (
            tuple_of(vec![builtin("integer")]),
            tuple_of(vec![builtin("integer"), builtin("integer")]),
            false,
            "tuple arity mismatch",
        ),
        // Union widening: A <: (A | B)
        (
            builtin("integer"),
            union_of(vec![builtin("integer"), atom_lit("undefined")]),
            true,
            "integer() <: (integer() | undefined)",
        ),
        // Union: every LHS variant must hit some RHS variant
        (
            union_of(vec![builtin("integer"), atom_lit("undefined")]),
            union_of(vec![builtin("any")]),
            true,
            "(integer() | undefined) <: (any())",
        ),
        // Function contravariance: tighter result, looser arg.
        (
            fixed_fun(vec![builtin("integer")], builtin("non_neg_integer")),
            fixed_fun(vec![builtin("non_neg_integer")], builtin("integer")),
            true,
            "fun((integer()) -> non_neg_integer()) <: fun((non_neg_integer()) -> integer())",
        ),
        // Function failing contravariance
        (
            fixed_fun(vec![builtin("non_neg_integer")], builtin("integer")),
            fixed_fun(vec![builtin("integer")], builtin("integer")),
            false,
            "argument type widened on LHS breaks contravariance",
        ),
        // Integer range narrowing
        (range(1, 10), range(0, 20), true, "1..10 <: 0..20"),
        (range(0, 20), range(1, 10), false, "0..20 not <: 1..10"),
        // Integer literal in range
        (integer_lit(5), range(0, 10), true, "5 <: 0..10"),
        (integer_lit(11), range(0, 10), false, "11 not <: 0..10"),
        // Non-related calls
        (
            builtin("integer"),
            builtin("atom"),
            false,
            "integer() not <: atom()",
        ),
    ];

    for (left, right, expected, label) in &cases {
        let got = lattice_subtype(left, right);
        assert_eq!(
            got, *expected,
            "subtype_table case `{label}`: lattice expected {expected}, got {got}"
        );
    }
}

#[test]
fn reflexivity_holds_with_different_anno() {
    // The same shape with different anno values must still be a
    // subtype of itself in both directions via the lattice.
    let l = TypeExpr::Integer {
        value: 1,
        anno: Anno::default(),
    };
    let r = TypeExpr::Integer {
        value: 1,
        anno: Anno::new(42),
    };
    assert!(lattice_subtype(&l, &r));
    assert!(lattice_subtype(&r, &l));
}
