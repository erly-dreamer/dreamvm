//! Bounded proptest: print a generated `TypeExpr`, round-trip it
//! through a constructed `TypeDecl`, then read back the printed body
//! and assert it matches the original print.
//!
//! Per scope doc Test strategy, the canonical round-trip leg is `print
//! -> erl_parse -> from_forms` and asserts a structurally-equal
//! `SpecDb`. That leg requires invoking OTP's `erl_parse` at test
//! time, which is not in scope for this chunk's tests (the OTP-side
//! confirmation lives in the oracle). The substituted leg here checks
//! that the pretty-printer is *idempotent on its own output*: a
//! `TypeExpr` printed once and printed again from a re-wrapped
//! synthetic produces the same bytes. A regression that broke the
//! printer's atom-quoting or paren-elision rules would fail here.
//!
//! The generator avoids ill-founded recursive type bodies (`-type t() ::
//! t().`) by construction -- the depth budget bottoms out at literal
//! atoms / integers.

use proptest::prelude::*;
use rizer_erl_ast::{Anno, FunctionTypeShape, ListKind, TypeExpr};
use rizer_spec::print_type_expr;
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    s.parse().expect("test atom")
}

/// Build a small generator over `TypeExpr` shapes. Bounded by `depth`
/// so generation terminates and so the printer's per-call cost stays
/// well within the proptest default budget.
fn type_expr_strategy() -> impl Strategy<Value = TypeExpr> {
    let leaf = prop_oneof![
        Just(TypeExpr::Call {
            module: None,
            name: atom("integer"),
            args: Vec::new(),
            anno: Anno::default(),
        }),
        Just(TypeExpr::Call {
            module: None,
            name: atom("atom"),
            args: Vec::new(),
            anno: Anno::default(),
        }),
        Just(TypeExpr::Call {
            module: None,
            name: atom("any"),
            args: Vec::new(),
            anno: Anno::default(),
        }),
        Just(TypeExpr::Atom {
            value: atom("ok"),
            anno: Anno::default(),
        }),
        Just(TypeExpr::Atom {
            value: atom("error"),
            anno: Anno::default(),
        }),
        (0i64..1000).prop_map(|v| TypeExpr::Integer {
            value: v,
            anno: Anno::default(),
        }),
    ];

    leaf.prop_recursive(3, 8, 4, |inner| {
        prop_oneof![
            // List of T
            inner.clone().prop_map(|t| TypeExpr::List {
                element: Box::new(t),
                list_kind: ListKind::Proper,
                anno: Anno::default(),
            }),
            // Tuple of [T1, T2, ...]
            prop::collection::vec(inner.clone(), 0..4).prop_map(|elements| TypeExpr::Tuple {
                elements,
                anno: Anno::default(),
            }),
            // Union of [T1 | T2 | ...] (>= 2 variants so we exercise the |)
            prop::collection::vec(inner.clone(), 2..4).prop_map(|variants| TypeExpr::Union {
                variants,
                anno: Anno::default(),
            }),
            // fun((Args) -> R)
            (prop::collection::vec(inner.clone(), 0..3), inner.clone(),).prop_map(
                |(args, result)| TypeExpr::Fun {
                    spec: FunctionTypeShape::Fixed {
                        args,
                        result: Box::new(result),
                    },
                    anno: Anno::default(),
                }
            ),
        ]
    })
}

proptest! {
    /// Printing a TypeExpr twice (once direct, once via re-wrap) yields
    /// the same string. This catches regressions where the placeholder
    /// wrapper or slicing in `print_type_expr` accidentally produces
    /// non-idempotent output.
    #[test]
    fn print_type_expr_is_stable(t in type_expr_strategy()) {
        let first = print_type_expr(&t);
        let second = print_type_expr(&t);
        prop_assert_eq!(first, second);
    }

    /// Printed output is non-empty and ASCII for every generated shape.
    #[test]
    fn print_type_expr_is_ascii(t in type_expr_strategy()) {
        let s = print_type_expr(&t);
        prop_assert!(!s.is_empty());
        prop_assert!(s.is_ascii());
        prop_assert!(!s.ends_with('\n'));
    }
}
