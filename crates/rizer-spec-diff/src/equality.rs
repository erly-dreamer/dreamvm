//! Anno-ignoring structural equality on `TypeExpr` and friends.
//!
//! See the crate-level documentation for *why* this exists:
//! `rizer_erl_ast::TypeExpr` derives `PartialEq` with the source-position
//! `Anno` field included on every variant, so two specs with identical
//! type bodies parsed from different lines compare as `!=`. A diff
//! cares about meaning, not source position; every comparison inside
//! this crate goes through the helpers below.
//!
//! Approach 1 from the scope-doc skeleton: walk both sides recursively,
//! compare every field except `anno`. No allocation; clearer about
//! intent than an "anno-normalised clone" approach.

use rizer_erl_ast::{FunctionType, FunctionTypeShape, MapTypeEntry, TypeConstraint, TypeExpr};

/// Anno-ignoring structural equality on a [`TypeExpr`].
///
/// Returns `true` iff the two trees are identical at every node *up
/// to* the `Anno` field. Recurses into every nested `TypeExpr`,
/// `FunctionTypeShape`, and `MapTypeEntry`. Atom and integer literals
/// compare by value; type variables compare by name; type calls
/// compare module + name + arg-list (the args themselves comparing
/// recursively).
pub fn type_expr_eq(left: &TypeExpr, right: &TypeExpr) -> bool {
    use TypeExpr::*;
    match (left, right) {
        (Var { name: n1, .. }, Var { name: n2, .. }) => n1 == n2,
        (Atom { value: v1, .. }, Atom { value: v2, .. }) => v1 == v2,
        (Integer { value: v1, .. }, Integer { value: v2, .. }) => v1 == v2,
        (BigInteger { value: v1, .. }, BigInteger { value: v2, .. }) => v1 == v2,
        (Char { value: v1, .. }, Char { value: v2, .. }) => v1 == v2,
        (
            Range {
                low: l1, high: h1, ..
            },
            Range {
                low: l2, high: h2, ..
            },
        ) => type_expr_eq(l1, l2) && type_expr_eq(h1, h2),
        (
            Binary {
                base_size: b1,
                unit: u1,
                ..
            },
            Binary {
                base_size: b2,
                unit: u2,
                ..
            },
        ) => type_expr_eq(b1, b2) && type_expr_eq(u1, u2),
        (Union { variants: v1, .. }, Union { variants: v2, .. }) => slice_eq(v1, v2),
        (
            Annotated {
                name: n1, body: b1, ..
            },
            Annotated {
                name: n2, body: b2, ..
            },
        ) => n1 == n2 && type_expr_eq(b1, b2),
        (Tuple { elements: e1, .. }, Tuple { elements: e2, .. }) => slice_eq(e1, e2),
        (Map { entries: e1, .. }, Map { entries: e2, .. }) => map_entries_eq(e1, e2),
        (
            Record {
                name: n1,
                field_overrides: f1,
                ..
            },
            Record {
                name: n2,
                field_overrides: f2,
                ..
            },
        ) => n1 == n2 && map_entries_eq(f1, f2),
        (
            List {
                element: e1,
                list_kind: k1,
                ..
            },
            List {
                element: e2,
                list_kind: k2,
                ..
            },
        ) => k1 == k2 && type_expr_eq(e1, e2),
        (
            Call {
                module: m1,
                name: n1,
                args: a1,
                ..
            },
            Call {
                module: m2,
                name: n2,
                args: a2,
                ..
            },
        ) => m1 == m2 && n1 == n2 && slice_eq(a1, a2),
        (Fun { spec: s1, .. }, Fun { spec: s2, .. }) => function_type_shape_eq(s1, s2),
        // Cross-variant: not equal.
        _ => false,
    }
}

/// Anno-ignoring equality on a clause's [`FunctionType`].
///
/// Walks `args`, `result`, and `constraints`. Constraint lists must
/// match in order (a reorder reflects different absform, even if the
/// constraint set is semantically equivalent; alpha-equivalence is
/// scope-doc deferred work).
pub fn function_type_eq(left: &FunctionType, right: &FunctionType) -> bool {
    slice_eq(&left.args, &right.args)
        && type_expr_eq(&left.result, &right.result)
        && constraints_eq(&left.constraints, &right.constraints)
}

fn function_type_shape_eq(left: &FunctionTypeShape, right: &FunctionTypeShape) -> bool {
    use FunctionTypeShape::*;
    match (left, right) {
        (Any, Any) => true,
        (AnyArity { result: r1 }, AnyArity { result: r2 }) => type_expr_eq(r1, r2),
        (
            Fixed {
                args: a1,
                result: r1,
            },
            Fixed {
                args: a2,
                result: r2,
            },
        ) => slice_eq(a1, a2) && type_expr_eq(r1, r2),
        _ => false,
    }
}

fn map_entries_eq(left: &[MapTypeEntry], right: &[MapTypeEntry]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().zip(right.iter()).all(|(l, r)| {
        l.kind == r.kind && type_expr_eq(&l.key, &r.key) && type_expr_eq(&l.value, &r.value)
    })
}

fn constraints_eq(left: &[TypeConstraint], right: &[TypeConstraint]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right.iter())
        .all(|(l, r)| l.name == r.name && slice_eq(&l.args, &r.args))
}

fn slice_eq(left: &[TypeExpr], right: &[TypeExpr]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right.iter())
            .all(|(l, r)| type_expr_eq(l, r))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_erl_ast::Anno;
    use rizer_symbols::Atom;

    fn atom(s: &str) -> Atom {
        s.parse().unwrap()
    }

    #[test]
    fn integer_literal_eq_ignoring_anno() {
        let left = TypeExpr::Integer {
            value: 42,
            anno: Anno::default(),
        };
        let right = TypeExpr::Integer {
            value: 42,
            anno: Anno::new(99),
        };
        // The two trees are equal in body even though anno differs.
        assert!(type_expr_eq(&left, &right));
        // Sanity: the derived PartialEq disagrees, which is exactly
        // the bug this helper exists to dodge.
        assert_ne!(left, right);
    }

    #[test]
    fn atom_literal_eq_by_value() {
        let l = TypeExpr::Atom {
            value: atom("ok"),
            anno: Anno::default(),
        };
        let r = TypeExpr::Atom {
            value: atom("ok"),
            anno: Anno::default(),
        };
        let other = TypeExpr::Atom {
            value: atom("error"),
            anno: Anno::default(),
        };
        assert!(type_expr_eq(&l, &r));
        assert!(!type_expr_eq(&l, &other));
    }

    #[test]
    fn nested_call_walks_arg_list() {
        let l = TypeExpr::Call {
            module: None,
            name: atom("integer"),
            args: vec![],
            anno: Anno::default(),
        };
        let r = TypeExpr::Call {
            module: None,
            name: atom("integer"),
            args: vec![],
            anno: Anno::default(),
        };
        assert!(type_expr_eq(&l, &r));
    }

    #[test]
    fn char_literal_eq_ignoring_anno() {
        let left = TypeExpr::Char {
            value: 'a' as u32,
            anno: Anno::default(),
        };
        let right = TypeExpr::Char {
            value: 'a' as u32,
            anno: Anno::new(99),
        };
        // Same codepoint, different source position: equal.
        assert!(type_expr_eq(&left, &right));
        // Sanity: derived PartialEq disagrees because anno differs.
        assert_ne!(left, right);

        // Different codepoints: not equal.
        let other = TypeExpr::Char {
            value: 'b' as u32,
            anno: Anno::default(),
        };
        assert!(!type_expr_eq(&left, &other));
    }

    #[test]
    fn cross_variant_inequality() {
        let l = TypeExpr::Call {
            module: None,
            name: atom("integer"),
            args: vec![],
            anno: Anno::default(),
        };
        let r = TypeExpr::Atom {
            value: atom("integer"),
            anno: Anno::default(),
        };
        assert!(!type_expr_eq(&l, &r));
    }
}
