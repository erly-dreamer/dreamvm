//! Simple subtyping predicate over [`TypeExpr`].
//!
//! Implements the v0.1 rules from the scope doc -- a deliberately
//! limited "yes / no / don't know" answer to "is left a subtype of
//! right?". Anything outside the documented rules returns `false`;
//! the consumer of the predicate ([`crate::diff`]) interprets a
//! "neither direction holds" pair as `Comparison::Incomparable` and
//! lifts that to [`crate::FunctionSpecDiff::Ambiguous`] in the
//! aggregate verdict.
//!
//! The predicate does *not* unfold type aliases. Two specs
//! referencing `my_type/0` compare as `Call { name: my_type, args: [] }`
//! on both sides; if `my_type` was redefined to a different body, that
//! surfaces in [`crate::TypeDeclDiff`], not in
//! [`crate::FunctionSpecDiff`].
//!
//! Reference: scope doc lines 121-167 (the rule list) and OTP's own
//! `lib/dialyzer/src/erl_types.erl` for the spiritual ancestor.

use rizer_erl_ast::{ListKind, TypeExpr};

use crate::equality::type_expr_eq;

/// Is `left` a subtype of `right` under the simple v0.1 predicate?
///
/// Returns `true` for the documented widening rules and structural
/// recursion through tuple / list / function / union shapes.
/// Returns `false` for anything else -- including cases the predicate
/// could in principle decide but does not (alias unfolding, recursive
/// types, opaque-type semantic comparison). The consumer
/// [`crate::diff`] reads the absence of a verdict in either direction
/// as `Incomparable`, which lifts to
/// [`crate::FunctionSpecDiff::Ambiguous`] in the aggregate.
///
/// The predicate is symmetric only when both sides are anno-ignoring
/// structurally equal -- that is the reflexivity rule. Otherwise the
/// directionality matters: `A <: B` does not imply `B <: A`.
pub fn is_subtype(left: &TypeExpr, right: &TypeExpr) -> bool {
    // Reflexivity (anno-ignoring): trivially true.
    if type_expr_eq(left, right) {
        return true;
    }

    // T <: any() always holds (top).
    if is_call(right, None, "any", 0) {
        return true;
    }

    // none() <: T always holds (bottom).
    if is_call(left, None, "none", 0) {
        return true;
    }

    // Union widening on the right: A <: (B | C) iff A <: B || A <: C.
    if let TypeExpr::Union { variants, .. } = right {
        // If LEFT is also a union, every variant of LEFT must subtype
        // some variant of RIGHT.
        if let TypeExpr::Union {
            variants: left_variants,
            ..
        } = left
        {
            return left_variants
                .iter()
                .all(|lv| variants.iter().any(|rv| is_subtype(lv, rv)));
        }
        // LEFT is atomic against RIGHT union: subtype if any RIGHT
        // variant covers it.
        return variants.iter().any(|rv| is_subtype(left, rv));
    }

    // Union widening on the left only (right is not a union): every
    // LEFT variant must subtype the (atomic) RIGHT.
    if let TypeExpr::Union { variants, .. } = left {
        return variants.iter().all(|lv| is_subtype(lv, right));
    }

    // Built-in widenings on numeric types.
    if let Some(verdict) = builtin_numeric_subtype(left, right) {
        return verdict;
    }

    // Built-in widenings on binary / bitstring.
    if is_call(left, None, "binary", 0) && is_call(right, None, "bitstring", 0) {
        return true;
    }

    // Atom-literal subtype of `atom()`.
    if matches!(left, TypeExpr::Atom { .. }) && is_call(right, None, "atom", 0) {
        return true;
    }

    // List-shape subtyping.
    if let Some(verdict) = list_subtype(left, right) {
        return verdict;
    }

    // Tuple element-wise.
    if let (TypeExpr::Tuple { elements: l, .. }, TypeExpr::Tuple { elements: r, .. }) =
        (left, right)
    {
        return l.len() == r.len() && l.iter().zip(r.iter()).all(|(li, ri)| is_subtype(li, ri));
    }

    // Function contravariance.
    if let (TypeExpr::Fun { spec: l, .. }, TypeExpr::Fun { spec: r, .. }) = (left, right) {
        return fun_subtype(l, r);
    }

    // Integer-range narrowing.
    if let Some(verdict) = range_subtype(left, right) {
        return verdict;
    }

    false
}

/// Built-in numeric widening pairs.
///
/// Returns `Some(true)` when one of the documented widening rules
/// fires, `Some(false)` for an explicit numeric-shape mismatch the
/// predicate decides negatively, and `None` to signal "no built-in
/// numeric rule applies, fall through to the next rule".
fn builtin_numeric_subtype(left: &TypeExpr, right: &TypeExpr) -> Option<bool> {
    // pos_integer() <: non_neg_integer() <: integer().
    // (Reflexivity is handled above; so we only need the strict
    // widenings here.)
    if is_call(left, None, "pos_integer", 0)
        && (is_call(right, None, "non_neg_integer", 0) || is_call(right, None, "integer", 0))
    {
        return Some(true);
    }
    if is_call(left, None, "non_neg_integer", 0) && is_call(right, None, "integer", 0) {
        return Some(true);
    }

    // An integer literal or range is a subtype of `integer()`,
    // `non_neg_integer()` (when `>= 0`), `pos_integer()` (when `> 0`).
    if is_call(right, None, "integer", 0)
        && matches!(
            left,
            TypeExpr::Integer { .. } | TypeExpr::BigInteger { .. } | TypeExpr::Range { .. }
        )
    {
        return Some(true);
    }
    if is_call(right, None, "non_neg_integer", 0)
        && let TypeExpr::Integer { value, .. } = left
        && *value >= 0
    {
        return Some(true);
    }
    if is_call(right, None, "pos_integer", 0)
        && let TypeExpr::Integer { value, .. } = left
        && *value > 0
    {
        return Some(true);
    }

    None
}

/// List-shape subtyping. Returns `None` when neither side is a list-
/// shape and the next rule should be tried.
fn list_subtype(left: &TypeExpr, right: &TypeExpr) -> Option<bool> {
    // [T] <: list().
    if is_call(right, None, "list", 0) {
        // Any list-shape on the left subtypes `list()`.
        if matches!(left, TypeExpr::List { .. }) {
            return Some(true);
        }
        // The empty-list literal also subtypes `list()`. The empty
        // list is the absform call `nil()` (`Nil` type) per the
        // builder; we accept either spelling.
        if is_call(left, None, "nil", 0) {
            return Some(true);
        }
    }

    // nil() <: list(T) (one-arg list).
    if is_call(right, None, "list", 1) && is_call(left, None, "nil", 0) {
        return Some(true);
    }

    // [] <: [T]: empty proper list subtypes any proper list. v0.1
    // surfaces "[]" as the call `nil()` (preferred) or as a
    // `List { element: any() }`-shaped thing in some absform
    // serialisations; accept the call form.
    if let TypeExpr::List {
        element: r_element,
        list_kind: ListKind::Proper,
        ..
    } = right
        && is_call(left, None, "nil", 0)
    {
        // [] is a subtype of any proper list parameterised over T.
        // We do not need to inspect r_element since [] inhabits any
        // such [T].
        let _ = r_element;
        return Some(true);
    }

    // [A] <: [B] iff A <: B; same shape required (both Proper or both
    // Nonempty). A nonempty list is a subtype of a proper list with
    // the same element (every nonempty list is also a list).
    if let (
        TypeExpr::List {
            element: l_el,
            list_kind: l_kind,
            ..
        },
        TypeExpr::List {
            element: r_el,
            list_kind: r_kind,
            ..
        },
    ) = (left, right)
    {
        let kind_ok = match (l_kind, r_kind) {
            (ListKind::Proper, ListKind::Proper) => true,
            (ListKind::Nonempty, ListKind::Nonempty) => true,
            // [T,...] <: [T] (every nonempty list is a list).
            (ListKind::Nonempty, ListKind::Proper) => true,
            // [T] is not a subtype of [T,...] (it might be empty).
            (ListKind::Proper, ListKind::Nonempty) => false,
        };
        if kind_ok {
            return Some(is_subtype(l_el, r_el));
        }
        return Some(false);
    }

    None
}

/// Integer-range narrowing. `1..10 <: 0..20` because the inner range
/// fits inside the outer one. v0.1 only handles the case where both
/// bounds are concrete `i64` literals; bigint or non-literal bounds
/// fall through to `None` (the consumer reads that as not-a-subtype).
fn range_subtype(left: &TypeExpr, right: &TypeExpr) -> Option<bool> {
    if let (
        TypeExpr::Range {
            low: l_lo,
            high: l_hi,
            ..
        },
        TypeExpr::Range {
            low: r_lo,
            high: r_hi,
            ..
        },
    ) = (left, right)
    {
        let l_lo = literal_i64(l_lo)?;
        let l_hi = literal_i64(l_hi)?;
        let r_lo = literal_i64(r_lo)?;
        let r_hi = literal_i64(r_hi)?;
        return Some(r_lo <= l_lo && l_hi <= r_hi);
    }
    // Single integer literal as a subtype of a range.
    if let (TypeExpr::Integer { value, .. }, TypeExpr::Range { low, high, .. }) = (left, right) {
        let lo = literal_i64(low)?;
        let hi = literal_i64(high)?;
        return Some(lo <= *value && *value <= hi);
    }
    None
}

fn literal_i64(t: &TypeExpr) -> Option<i64> {
    if let TypeExpr::Integer { value, .. } = t {
        Some(*value)
    } else {
        None
    }
}

/// Function-type subtyping (contravariant in args, covariant in
/// result).
fn fun_subtype(
    left: &rizer_erl_ast::FunctionTypeShape,
    right: &rizer_erl_ast::FunctionTypeShape,
) -> bool {
    use rizer_erl_ast::FunctionTypeShape::*;
    match (left, right) {
        // fun() is the top of fun-types only against itself; against
        // a fixed-shape RHS the simple predicate gives up (any fun
        // could match, but the simple predicate is honest about not
        // knowing which inhabit which).
        (Any, Any) => true,
        (AnyArity { result: r_l }, AnyArity { result: r_r }) => is_subtype(r_l, r_r),
        (
            Fixed {
                args: a_l,
                result: r_l,
            },
            Fixed {
                args: a_r,
                result: r_r,
            },
        ) => {
            a_l.len() == a_r.len()
                // Contravariance: each B_i must subtype A_i.
                && a_l
                    .iter()
                    .zip(a_r.iter())
                    .all(|(li, ri)| is_subtype(ri, li))
                && is_subtype(r_l, r_r)
        }
        _ => false,
    }
}

/// True if `t` is the call shape `Module:Name(...)` with the given
/// module / name / arg-count. `module = None` matches a local call.
fn is_call(t: &TypeExpr, module: Option<&str>, name: &str, arity: usize) -> bool {
    if let TypeExpr::Call {
        module: m,
        name: n,
        args,
        ..
    } = t
    {
        let module_ok = match (module, m) {
            (None, None) => true,
            (Some(want), Some(got)) => got.as_str() == want,
            _ => false,
        };
        return module_ok && n.as_str() == name && args.len() == arity;
    }
    false
}

#[cfg(test)]
mod tests {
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
    /// no type variables in any of the subtype_table cases).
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
}
