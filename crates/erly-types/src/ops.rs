//! Lattice operations: union (`sup`), intersection (`inf`), negation,
//! subtype, emptiness.
//!
//! Each operation delegates to the BDD primitives in `bdd::apply` and
//! `bdd::leaf`. Cross-call memoisation is the ctx computed-table, so
//! repeated calls with the same arguments are cached.
//!
//! # Algebraic identities exposed
//!
//! - `sup(A, B) = sup(B, A)` (commutative)
//! - `sup(A, none()) = A`
//! - `sup(A, any()) = any()`
//! - `inf(A, B) = inf(B, A)`
//! - `inf(A, any()) = A`
//! - `inf(A, none()) = none()`
//! - `negate(negate(A)) = A`
//! - `is_subtype(A, B) iff is_empty(inf(A, negate(B)))`
//!
//! # In-module opaque transparency
//!
//! [`is_empty_in`] and [`is_subtype_in`] take an extra
//! `current_module: Option<&ModuleRef>`. When the caller is analysing
//! module `M` and a line in the BDD contains a positive `Opaque(M, ...)`,
//! the lattice expands the opaque body via the ctx body table so the
//! defining module sees its own opaque values transparently. `None` (or
//! any other module) preserves the conservative always-opaque behaviour.
//! [`is_empty`] and [`is_subtype`] are thin wrappers that pass `None`.

use erly_symbols::ModuleRef;

use crate::bdd;
use crate::bdd::TopKind;
use crate::bdd::node::BddNode;
use crate::ctx::{BinOp, Type, TypeCtx};
use crate::kind::AtomKind;

/// Type union: `sup(A, B)` is the smallest type containing all values of
/// `A` and all values of `B`. The recursive apply walk stops expanding
/// once its work passes the configured `expand_limit` budget; an
/// operation over budget returns `any()` without caching the fallback.
pub fn sup(ctx: &TypeCtx, a: Type, b: Type) -> Type {
    if let Some(hit) = ctx.computed_bin_get(BinOp::Or, a, b) {
        return hit;
    }
    let scope = crate::widening::BddOpScope::enter(ctx);
    if scope.over_limit() {
        return ctx.any();
    }
    let result = bdd::apply::bdd_or(ctx, a, b);
    if scope.over_limit() {
        return ctx.any();
    }
    ctx.computed_bin_put(BinOp::Or, a, b, result);
    result
}

/// Type intersection: `inf(A, B)` contains exactly the values that are in
/// both `A` and `B`. The recursive apply walk stops expanding once its
/// work passes the configured `expand_limit` budget; an operation over
/// budget returns `any()` without caching the fallback.
pub fn inf(ctx: &TypeCtx, a: Type, b: Type) -> Type {
    if let Some(hit) = ctx.computed_bin_get(BinOp::And, a, b) {
        return hit;
    }
    let scope = crate::widening::BddOpScope::enter(ctx);
    if scope.over_limit() {
        return ctx.any();
    }
    let result = bdd::apply::bdd_and(ctx, a, b);
    if scope.over_limit() {
        return ctx.any();
    }
    ctx.computed_bin_put(BinOp::And, a, b, result);
    result
}

/// Type negation: `negate(T)` is the type containing every value not in
/// `T`.
pub fn negate(ctx: &TypeCtx, t: Type) -> Type {
    if let Some(hit) = ctx.computed_not_get(t) {
        return hit;
    }
    let result = bdd::apply::bdd_not(ctx, t);
    ctx.computed_not_put(t, result);
    result
}

/// Subtype check parameterised on the calling context's module.
///
/// When `current_module == Some(M)` and `a` or `b` mentions
/// `Opaque(M, ...)`, the lattice substitutes the opaque atom with its
/// resolved body before the intersection / negation are constructed.
/// Decided as `is_empty(a & ~b)`. The BDD budget is checked on entry and
/// again after constructing `~b` and `a & ~b`; past the limit the check
/// returns the conservative `false` (subtype not proven) without
/// caching. The delegated emptiness walk charges its own constructions
/// against the same counter and returns its decided answer directly.
pub fn is_subtype_in(ctx: &TypeCtx, a: Type, b: Type, current_module: Option<&ModuleRef>) -> bool {
    let (a, b) = if let Some(cm) = current_module {
        (
            bdd::substitute::substitute_in_module_opaques(ctx, a, cm),
            bdd::substitute::substitute_in_module_opaques(ctx, b, cm),
        )
    } else {
        (a, b)
    };
    if a == b {
        return true;
    }
    // Cheap shortcuts that avoid building the negated BDD and the
    // emptiness walk in the common cases. Sound regardless of
    // `current_module`: none() <: T; T <: any(); and two disjoint-kind
    // single-positive shapes share no value when `a != none()`.
    if ctx.is_false(a) {
        return true;
    }
    if ctx.is_true(b) {
        return true;
    }
    if let (Some(ka), Some(kb)) = (
        single_positive_top_kind(ctx, a),
        single_positive_top_kind(ctx, b),
    ) && ka != kb
    {
        return false;
    }
    // This path constructs `a & ~b`, so it is subject to the same
    // expand-limit bound as `sup` / `inf`: establish a top-level
    // `BddOpScope` so `bump_node_count` accumulates against a counter that
    // is reset on entry and consulted here, rather than drifting across
    // unrelated calls. Over the limit, return the conservative `false`
    // (cannot prove a subtype). The nested `is_empty_in` enters a
    // non-owning scope and shares this counter.
    let scope = crate::widening::BddOpScope::enter(ctx);
    if scope.over_limit() {
        return false;
    }
    let neg_b = bdd::apply::bdd_not(ctx, b);
    let inter = bdd::apply::bdd_and(ctx, a, neg_b);
    if scope.over_limit() {
        return false;
    }
    is_empty_in(ctx, inter, current_module)
}

/// Subtype check: `is_subtype(A, B)` iff every value of `A` is also a
/// value of `B`. Thin wrapper over [`is_subtype_in`] with no in-module
/// opaque transparency.
pub fn is_subtype(ctx: &TypeCtx, a: Type, b: Type) -> bool {
    is_subtype_in(ctx, a, b, None)
}

/// Emptiness check parameterised on the calling context's module.
///
/// In-module opaques are substituted with their bodies up front before
/// the emptiness walk; out-of-module opaques keep their nominal reference
/// while their arguments are still traversed. The BDD budget is checked
/// on entry, after the substitution, and again after the leaf walk; past
/// the limit the check returns the conservative `false` (not provably
/// empty) without caching. The walk charges its constructions against
/// the same counter, and the recursive apply walkers stop expanding once
/// the counter passes the cap.
pub fn is_empty_in(ctx: &TypeCtx, t: Type, current_module: Option<&ModuleRef>) -> bool {
    // The emptiness walk merges map shapes and resolves bodies, both of
    // which construct BDDs (`bdd_and`). Establish a top-level `BddOpScope`
    // so those constructions are bounded by the same `expand_limit` as
    // `sup` / `inf`; over the limit, return the conservative `false`
    // (cannot prove empty). When called from `is_subtype_in` this nests as
    // a non-owning scope sharing the existing counter.
    let scope = crate::widening::BddOpScope::enter(ctx);
    if scope.over_limit() {
        return false;
    }
    let t = if let Some(cm) = current_module {
        bdd::substitute::substitute_in_module_opaques(ctx, t, cm)
    } else {
        t
    };
    if scope.over_limit() {
        return false;
    }
    let decided = bdd::leaf::is_empty_bdd(ctx, t, current_module);
    // The leaf walk performs nested BDD work of its own (map merging,
    // function subset decisions, improper-list unfolds). Recheck the
    // counter before trusting the decided answer: past the budget the
    // op stays conservative ("not provably empty"), matching the
    // `sup` / `inf` wrappers, and the answer is not cached anywhere.
    if scope.over_limit() {
        return false;
    }
    decided
}

/// Emptiness check. Thin wrapper over [`is_empty_in`] with no in-module
/// opaque transparency.
pub fn is_empty(ctx: &TypeCtx, t: Type) -> bool {
    is_empty_in(ctx, t, None)
}

/// Erlang's binary arithmetic promotion rule for `+`, `-`, `*`.
///
/// Returns `integer()` when both operands are statically integer,
/// `float()` when either is float (Erlang's mixed-arithmetic rule always
/// produces float), and `number()` otherwise. `/` is always `float()` and
/// is not part of this rule.
pub fn arithmetic_promotion(ctx: &TypeCtx, lhs: Type, rhs: Type) -> Type {
    let int = ctx.integer();
    let flt = ctx.float();
    if is_subtype(ctx, lhs, int) && is_subtype(ctx, rhs, int) {
        int
    } else if is_subtype(ctx, lhs, flt) || is_subtype(ctx, rhs, flt) {
        flt
    } else {
        ctx.number()
    }
}

/// Erlang's unary arithmetic promotion for `+X` and `-X`: the
/// intersection of the operand with `number()`.
pub fn unary_arithmetic_promotion(ctx: &TypeCtx, operand: Type) -> Type {
    let num = ctx.number();
    inf(ctx, operand, num)
}

/// If `t` is the canonical "single positive atom" shape with a rigid
/// (guaranteed-non-empty) leaf atom, return its top-level kind. Returns
/// `None` for richer shapes and for compound atoms whose value-set could
/// be empty even though the BDD branch is not `False`.
fn single_positive_top_kind(ctx: &TypeCtx, t: Type) -> Option<TopKind> {
    let BddNode::Branch {
        atom,
        if_in,
        if_out,
    } = ctx.node(t)
    else {
        return None;
    };
    if !ctx.is_true(if_in) || !ctx.is_false(if_out) {
        return None;
    }
    if !is_rigid_leaf_atom(&atom) {
        return None;
    }
    bdd::apply::atom_top_kind(&atom)
}

/// `true` for atoms guaranteed non-empty as the sole positive in a BDD
/// line. Compound atoms whose inner types could drag the value-set to
/// empty (tuple, cons, map, function, user-type, opaque) return `false`.
fn is_rigid_leaf_atom(atom: &AtomKind) -> bool {
    match atom {
        AtomKind::AtomLit(_)
        | AtomKind::AtomAny
        | AtomKind::IntRange(_)
        | AtomKind::FloatLit(_)
        | AtomKind::Float
        | AtomKind::Bitstring { .. }
        | AtomKind::TupleAny
        | AtomKind::EmptyList
        | AtomKind::ProperList(_)
        | AtomKind::FunctionAny
        | AtomKind::Pid
        | AtomKind::Port
        | AtomKind::Reference => true,
        AtomKind::Tuple(_)
        | AtomKind::Cons(_, _)
        | AtomKind::ImproperList(_)
        | AtomKind::Map(_)
        | AtomKind::Function(_, _)
        | AtomKind::FunctionAnyArity(_)
        | AtomKind::Param(_)
        | AtomKind::UserType(_, _)
        | AtomKind::Opaque(_, _) => false,
    }
}

#[cfg(test)]
#[test]
fn nested_budget_fallback_does_not_poison_binary_cache() {
    use crate::widening::{BddOpScope, WideningParams, bump_node_count};

    let ctx = TypeCtx::with_widening(WideningParams {
        expand_limit: 3,
        ..WideningParams::default()
    });
    let (a, b) = (ctx.integer(), ctx.atom_any());
    for (operation, expected) in [
        (
            sup as fn(&TypeCtx, Type, Type) -> Type,
            bdd::apply::bdd_or(&ctx, a, b),
        ),
        (inf, ctx.none()),
    ] {
        let scope = BddOpScope::enter(&ctx);
        bump_node_count(&ctx);
        assert_eq!(operation(&ctx, a, b), ctx.any());
        drop(scope);
        assert_eq!(operation(&ctx, a, b), expected);
    }
}

#[cfg(test)]
#[test]
fn shared_child_merges_charge_one_budget_visit_per_distinct_pair() {
    use crate::widening::WideningParams;
    use erly_symbols::Atom;

    let ctx = TypeCtx::with_widening(WideningParams {
        expand_limit: 2,
        ..WideningParams::default()
    });
    let a = ctx.tuple(vec![ctx.atom_any(); 3]);
    let b = ctx.tuple(vec![ctx.atom_lit(Atom::known("ok")); 3]);

    // The outer visit and one distinct child pair exhaust the budget of
    // two; the two repeated child pairs hit the shared apply cache and
    // are charged nothing, so the specific tuple is returned instead of
    // the conservative any().
    assert_eq!(inf(&ctx, a, b), b);
}
