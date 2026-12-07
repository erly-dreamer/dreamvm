//! Per-kind emptiness rules at the BDD leaves.
//!
//! `is_empty` walks the BDD path-by-path, accumulating positive and
//! negative atom constraints. At each leaf reached via a True branch the
//! accumulated line is checked for unsatisfiability against every kind
//! individually. The whole BDD is empty iff every reachable True leaf is
//! empty under its accumulated constraints.

use std::collections::HashMap;

use erly_symbols::{ModuleRef, TypeRef};

use crate::bdd::TopKind;
use crate::bdd::apply::{atom_top_kind, bdd_and, bdd_not};
use crate::bdd::node::BddNode;
use crate::bdd::order::{cmp_atom, cmp_int_bound};
use crate::ctx::{Type, TypeCtx};
use crate::kind::{
    AtomKind, FloatLit, ImproperListAtom, IntBound, IntRange, MapShape, NamedTypeArgs, bound_le,
    int_range_contains, max_bound, min_bound,
};

/// Decide emptiness for a BDD-encoded type.
///
/// `current_module` carries the calling context's module identity for
/// in-module opaque transparency: when a positive `Opaque(M, ...)` atom
/// is observed and `current_module == Some(M)`, the lattice expands the
/// opaque body via the ctx body table so the defining module sees its own
/// opaque values transparently. `None` (or any other module) preserves
/// the conservative always-opaque behaviour.
pub fn is_empty_bdd(ctx: &TypeCtx, t: Type, current_module: Option<&ModuleRef>) -> bool {
    // Start each outermost emptiness walk with a clean unfold-limit
    // record; nested proofs (per-kind checks, subset walks) leave the
    // flag untouched so a give-up stays visible to every consumer inside
    // this walk.
    ctx.bdd_unfold_gave_up.set(false);
    is_empty_with_assumptions(ctx, t, &HashMap::new(), current_module)
}

/// Variant of [`is_empty_bdd`] that lets the caller seed assumptions for
/// already-in-flight `Type` queries (used by recursive type resolution to
/// break cycles). An entry `(t, true)` means "assume `t` is empty";
/// `(t, false)` means "assume `t` is non-empty"; no entry is decided
/// structurally.
pub(crate) fn is_empty_with_assumptions(
    ctx: &TypeCtx,
    t: Type,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    if let Some(&assumed) = assumptions.get(&t) {
        return assumed;
    }
    // D-OPAQUE-VIEW: substitute any in-module Opaque atoms with their
    // resolved bodies before walking, so cross-kind disjointness and the
    // per-kind merge rules operate on the body shape.
    let walk_target = if let Some(cm) = current_module {
        crate::bdd::substitute::substitute_in_module_opaques(ctx, t, cm)
    } else {
        t
    };
    if let Some(&assumed) = assumptions.get(&walk_target) {
        return assumed;
    }
    // Streaming walk: short-circuit the moment we find a satisfiable True
    // path.
    walk_paths_streaming(ctx, walk_target, &mut |line| {
        line_is_empty(ctx, line, assumptions, current_module)
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Line {
    positive: Vec<AtomKind>,
    negative: Vec<AtomKind>,
}

/// Walk every path in the BDD that ends at True. For each True leaf,
/// invoke `check` on the accumulated `Line`. Returns `true` iff every
/// reached path was empty per `check`; short-circuits and returns `false`
/// the moment `check` returns `false` for any path.
///
/// Iterative (explicit continuation stack) to avoid mapping BDD depth
/// onto Rust call-stack frames; deep types can produce BDDs hundreds of
/// levels deep.
fn walk_paths_streaming<F>(ctx: &TypeCtx, root: Type, check: &mut F) -> bool
where
    F: FnMut(&Line) -> bool,
{
    struct BranchCont {
        /// Path lengths just before entering the in-branch. The branch atom
        /// remains at `positive[positive_len]` until this continuation is
        /// resumed, then moves to the negative path for the out-branch.
        positive_len: usize,
        negative_len: usize,
        out: Type,
    }

    let mut current = Line::default();
    let mut continuations: Vec<BranchCont> = Vec::new();
    let mut node = root;

    loop {
        match ctx.node(node) {
            BddNode::False => {
                // Dead-end path; no True leaf reached.
            }
            BddNode::True => {
                if !check(&current) {
                    return false;
                }
            }
            BddNode::Branch {
                atom,
                if_in,
                if_out,
            } => {
                continuations.push(BranchCont {
                    positive_len: current.positive.len(),
                    negative_len: current.negative.len(),
                    out: if_out,
                });
                current.positive.push(atom);
                node = if_in;
                continue;
            }
        }

        match continuations.pop() {
            None => break,
            Some(BranchCont {
                positive_len,
                negative_len,
                out,
            }) => {
                current.positive.truncate(positive_len + 1);
                let atom = current
                    .positive
                    .pop()
                    .expect("branch atom remains on the positive path");
                current.negative.truncate(negative_len);
                current.negative.push(atom);
                node = out;
            }
        }
    }

    true
}

fn line_is_empty(
    ctx: &TypeCtx,
    line: &Line,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    // 1. Cross-kind contradictions among positives. Two positives drawn
    //    from incompatible kinds force the line empty. `User` is excluded
    //    because its kind is decided by the registered body. Opaques
    //    remaining after projection have their nominal kind.
    let mut first_kind: Option<TopKind> = None;
    for p in &line.positive {
        if let Some(k) = atom_top_kind(p) {
            if matches!(k, TopKind::User) {
                continue;
            }
            match first_kind {
                None => first_kind = Some(k),
                Some(seen) if seen != k => return true,
                Some(_) => {}
            }
        }
    }

    // 2. Positive subsumed by a negative: `p AND ~n` with `p <: n` is
    //    empty.
    for p in &line.positive {
        for n in &line.negative {
            if atom_subset(p, n) {
                return true;
            }
        }
    }

    // 3. Per-kind emptiness rules.
    positives_disjoint_in_kind(ctx, line, assumptions, current_module)
}

fn positives_disjoint_in_kind(
    ctx: &TypeCtx,
    line: &Line,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    if check_atom_lit_kind(line) {
        return true;
    }
    if check_int_range_kind(line) {
        return true;
    }
    if check_float_lit_kind(line) {
        return true;
    }
    if check_tuple_kind(ctx, line, assumptions, current_module) {
        return true;
    }
    if check_function_kind(ctx, line, assumptions, current_module) {
        return true;
    }
    if check_map_kind(ctx, line, assumptions, current_module) {
        return true;
    }
    if check_list_kind(ctx, line, assumptions, current_module) {
        return true;
    }
    if check_bitstring_kind(ctx, line) {
        return true;
    }
    if check_user_type_kind(ctx, line, assumptions, current_module) {
        return true;
    }
    if check_opaque_kind(ctx, line, assumptions, current_module) {
        return true;
    }
    false
}

// ---------------------------------------------------------------------
// Atom literal kind
// ---------------------------------------------------------------------

fn check_atom_lit_kind(line: &Line) -> bool {
    let mut first_lit: Option<&str> = None;
    let mut has_atom_any = false;
    for p in &line.positive {
        match p {
            AtomKind::AtomLit(s) => match first_lit {
                None => first_lit = Some(s.as_str()),
                Some(first) if first != s.as_str() => return true,
                Some(_) => {}
            },
            AtomKind::AtomAny => has_atom_any = true,
            _ => {}
        }
    }
    if (has_atom_any || first_lit.is_some())
        && line.negative.iter().any(|n| matches!(n, AtomKind::AtomAny))
    {
        return true;
    }
    if let Some(lit) = first_lit
        && line
            .negative
            .iter()
            .any(|n| matches!(n, AtomKind::AtomLit(s) if s.as_str() == lit))
    {
        return true;
    }
    false
}

// ---------------------------------------------------------------------
// Integer range kind
// ---------------------------------------------------------------------

fn check_int_range_kind(line: &Line) -> bool {
    let mut positive_range: Option<IntRange> = None;
    for p in &line.positive {
        if let AtomKind::IntRange(r) = p {
            // A reversed interval is the empty set: the contradiction is
            // local to the operand, independent of the other positives.
            if r.is_empty_interval() {
                return true;
            }
            positive_range = Some(match positive_range {
                None => *r,
                Some(acc) => match int_range_intersection(acc, *r) {
                    Some(merged) => merged,
                    None => return true,
                },
            });
        }
    }
    let mut neg_ranges: Vec<IntRange> = Vec::new();
    for n in &line.negative {
        if let AtomKind::IntRange(r) = n {
            neg_ranges.push(*r);
        }
    }
    if let Some(p_range) = positive_range
        && int_range_minus_negatives_is_empty(p_range, &mut neg_ranges)
    {
        return true;
    }
    false
}

fn int_range_intersection(a: IntRange, b: IntRange) -> Option<IntRange> {
    let low = max_bound(a.low, b.low);
    let high = min_bound(a.high, b.high);
    if bound_le(low, high) {
        Some(IntRange { low, high })
    } else {
        None
    }
}

fn int_range_minus_negatives_is_empty(p: IntRange, negatives: &mut [IntRange]) -> bool {
    negatives.sort_unstable_by(|a, b| cmp_int_bound(a.low, b.low));
    let mut covered = None;
    for n in negatives
        .iter()
        .filter_map(|n| int_range_intersection(p, *n))
    {
        // Sweep the covered prefix. Adjacency needs a successor only
        // between two finite endpoints, never at the unbounded edges.
        let continuous = match (covered, n.low) {
            (None, low) => low == p.low,
            (Some(IntBound::Value(high)), IntBound::Value(low)) => low <= high.saturating_add(1),
            (Some(high), low) => bound_le(low, high),
        };
        if !continuous {
            return false;
        }
        if bound_le(p.high, n.high) {
            return true;
        }
        covered = Some(covered.map_or(n.high, |high| max_bound(high, n.high)));
    }
    false
}

// ---------------------------------------------------------------------
// Float literal kind
// ---------------------------------------------------------------------

fn check_float_lit_kind(line: &Line) -> bool {
    // Equality here must be the canonical `FloatLit` equality (bitwise,
    // NaN-canonical), not raw `f64` comparison: the BDD distinguishes
    // +0.0 from -0.0 as separate literals, so a line claiming both is a
    // contradiction, and a line claiming +0.0 while excluding -0.0 is
    // satisfiable by +0.0.
    let mut first_float: Option<FloatLit> = None;
    let mut has_float = false;
    for p in &line.positive {
        match p {
            AtomKind::FloatLit(f) => match first_float {
                None => first_float = Some(*f),
                Some(first) if first != *f => return true,
                Some(_) => {}
            },
            AtomKind::Float => has_float = true,
            _ => {}
        }
    }
    if (has_float || first_float.is_some())
        && line.negative.iter().any(|n| matches!(n, AtomKind::Float))
    {
        return true;
    }
    if let Some(lit) = first_float
        && line
            .negative
            .iter()
            .any(|n| matches!(n, AtomKind::FloatLit(f) if *f == lit))
    {
        return true;
    }
    false
}

// ---------------------------------------------------------------------
// Tuple kind
// ---------------------------------------------------------------------

fn check_tuple_kind(
    ctx: &TypeCtx,
    line: &Line,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    let mut positive_tuples: Vec<&Vec<Type>> = Vec::new();
    let mut has_tuple_any = false;
    for p in &line.positive {
        match p {
            AtomKind::Tuple(elems) => positive_tuples.push(elems),
            AtomKind::TupleAny => has_tuple_any = true,
            _ => {}
        }
    }

    if !positive_tuples.is_empty() {
        let arity = positive_tuples[0].len();
        if positive_tuples.iter().any(|t| t.len() != arity) {
            return true;
        }
        let mut merged: Vec<Type> = (0..arity).map(|_| ctx.any()).collect();
        for t in &positive_tuples {
            for (i, c) in t.iter().enumerate() {
                merged[i] = bdd_and(ctx, merged[i], *c);
            }
        }
        if merged
            .iter()
            .any(|c| is_empty_with_assumptions(ctx, *c, assumptions, current_module))
        {
            return true;
        }
        let mut excluded = Vec::new();
        for n in &line.negative {
            match n {
                AtomKind::TupleAny => return true,
                AtomKind::Tuple(elems) if elems.len() == arity => excluded.push(elems.as_slice()),
                _ => {}
            }
        }
        return !excluded.is_empty()
            && tuple_product_covered(ctx, merged, &excluded, |t| {
                is_empty_with_assumptions(ctx, t, assumptions, current_module)
            });
    }

    has_tuple_any
        && line
            .negative
            .iter()
            .any(|n| matches!(n, AtomKind::TupleAny))
}

/// Subtract each excluded product. Split a product at the first
/// coordinate outside the exclusion, carrying the intersected prefix.
fn tuple_product_covered(
    ctx: &TypeCtx,
    product: Vec<Type>,
    excluded: &[&[Type]],
    empty: impl Fn(Type) -> bool,
) -> bool {
    use crate::widening::{BddOpScope, bump_node_count};

    let scope = BddOpScope::enter(ctx);
    let mut pending = vec![(0, product)];
    while let Some((index, mut product)) = pending.pop() {
        let Some(negative) = excluded.get(index) else {
            return false;
        };
        for (i, &constraint) in negative.iter().enumerate() {
            bump_node_count(ctx);
            if scope.over_limit() {
                return false;
            }
            let component = product[i];
            let outside = bdd_diff(ctx, component, constraint);
            if !empty(outside) {
                if index + 1 == excluded.len() {
                    return false;
                }
                product[i] = outside;
                pending.push((index + 1, product.clone()));
            }
            product[i] = bdd_and(ctx, component, constraint);
            if empty(product[i]) {
                break;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------
// Function kind: Frisch tally rule
// ---------------------------------------------------------------------

fn check_function_kind(
    ctx: &TypeCtx,
    line: &Line,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    use std::collections::BTreeMap;

    // Bucket atoms by kind. `FunctionAnyArity(R)` doesn't fit Castagna's
    // Frisch framework as a virtual arrow because in set-theoretic
    // semantics `(none -> R)` collapses to "all 1-arity functions"
    // (vacuous quantification on domain). We treat it as a separate
    // discriminator with its own subtype rules, applied alongside the
    // per-arity Frisch check.
    // `FunctionAnyArity(R)` whose range is semantically top is exactly
    // `FunctionAny` (every function has its range in `any`). The
    // `function_any_arity` constructor collapses the literal `ctx.any()`
    // case by identity, but a range that is semantically top yet minted
    // as a distinct arena index slips past that check. Recognise top
    // semantically here (complement empty) so `FunctionAnyArity(top)`
    // decides emptiness identically to `FunctionAny`; otherwise two equal
    // types give different subtype answers and transitivity breaks.
    let range_is_top = |r: Type| -> bool {
        is_empty_with_assumptions(ctx, bdd_not(ctx, r), assumptions, current_module)
    };

    let mut pos_by_arity: BTreeMap<usize, Vec<(&Vec<Type>, Type)>> = BTreeMap::new();
    let mut has_function_any_pos = false;
    let mut pos_any_arity_ranges: Vec<Type> = Vec::new();
    for p in &line.positive {
        match p {
            AtomKind::Function(d, r) => pos_by_arity.entry(d.len()).or_default().push((d, *r)),
            AtomKind::FunctionAny => has_function_any_pos = true,
            AtomKind::FunctionAnyArity(r) if range_is_top(*r) => has_function_any_pos = true,
            AtomKind::FunctionAnyArity(r) => pos_any_arity_ranges.push(*r),
            _ => {}
        }
    }

    let mut has_function_any_neg = false;
    let mut neg_any_arity_ranges: Vec<Type> = Vec::new();
    let mut neg_by_arity: BTreeMap<usize, Vec<(&Vec<Type>, Type)>> = BTreeMap::new();
    for n in &line.negative {
        match n {
            AtomKind::FunctionAny => has_function_any_neg = true,
            AtomKind::FunctionAnyArity(r) if range_is_top(*r) => has_function_any_neg = true,
            AtomKind::Function(d, r) => neg_by_arity.entry(d.len()).or_default().push((d, *r)),
            AtomKind::FunctionAnyArity(r) => neg_any_arity_ranges.push(*r),
            _ => {}
        }
    }

    // The classification loops above decide `range_is_top` through
    // emptiness proofs. One that reached the unfolding limit leaves the
    // top-range classification undecided, so the bucket checks below
    // would run on a guessed shape; give up with the conservative
    // non-empty answer instead.
    if ctx.bdd_unfold_gave_up.get() {
        return false;
    }

    let any_positive =
        !pos_by_arity.is_empty() || has_function_any_pos || !pos_any_arity_ranges.is_empty();

    // Early-true rule: if neg includes FunctionAny and there is any
    // positive function constraint, the line is empty (FunctionAny is the
    // top of the function lattice -- subtracting it removes everything).
    if has_function_any_neg && any_positive {
        return true;
    }

    // The value's range must satisfy (⋂ pos_any_arity_ranges) on the pos
    // side. Compute the combined range constraint; if the pos has
    // FunctionAnyArity contributions, this is the effective "range ceiling"
    // that any value in the line must respect.
    let any_ty = ctx.any();
    let pos_range_ceiling = if pos_any_arity_ranges.is_empty() {
        any_ty
    } else {
        let mut r = any_ty;
        for v in &pos_any_arity_ranges {
            r = crate::bdd::apply::bdd_and(ctx, r, *v);
        }
        r
    };
    if !pos_any_arity_ranges.is_empty()
        && is_empty_with_assumptions(ctx, pos_range_ceiling, assumptions, current_module)
    {
        // The positive FunctionAnyArity constraints require the range to
        // inhabit an empty intersection. No function value can satisfy
        // that all-arity range ceiling, even before concrete-arrow
        // bucket checks.
        return true;
    }

    // For concrete pos arrows: when there are pos_any_arity_ranges, every
    // concrete arrow's range must be a subtype of the ceiling, so the
    // per-arity range slot is tightened by intersecting with the ceiling.
    //
    // Narrowing alone is NOT enough, and this is the subtle part. A
    // positive `FunctionAnyArity(R)` is the statement `(any^k -> R)` at
    // every arity k, which is exactly how the negative side already
    // encodes it below. Expressing the positive only as a range ceiling
    // makes the two encodings non-dual, so a positive and a negative copy
    // of the SAME atom no longer cancel: narrowing pushes R into the range
    // slot of whatever concrete arrows happen to be present, and if such
    // an arrow has an empty domain -- `(none() -> any())`, which denotes
    // every k-arity function by vacuous quantification -- the narrowed
    // arrow says nothing at all, while the negative virtual arrow still
    // says something strong. Frisch then reports a witness for `X & ¬X`.
    //
    // That surfaced as `(a & b) <: a` failing (proptest
    // `join_absorbs_meet` / `de_morgan_intersection`) for
    // a = `fun((...) -> ¬ok)`,
    // b = `fun((...) -> tuple()) & fun((none()) -> any())`.
    //
    // So contribute the positive virtual arrows too, dual to the negative
    // ones. The ceiling narrowing stays: it is sound, cheap, and prunes
    // ranges before Frisch runs.

    // Per-arity sweep on the concrete-arrow buckets. Returns "non-empty"
    // the moment any bucket admits a witness. If every bucket empties,
    // fall through to the FunctionAny / FunctionAnyArity residue check.
    for (arity, pos_arrows) in &pos_by_arity {
        let neg_arrows: Vec<(&Vec<Type>, Type)> =
            neg_by_arity.get(arity).cloned().unwrap_or_default();

        // Build the arrows for Frisch with ranges narrowed by the
        // pos_range_ceiling when pos_any_arity_ranges contributes.
        let mut pos_owned: Vec<(Vec<Type>, Type)> = pos_arrows
            .iter()
            .map(|(d, r)| {
                let narrowed = if pos_any_arity_ranges.is_empty() {
                    *r
                } else {
                    crate::bdd::apply::bdd_and(ctx, *r, pos_range_ceiling)
                };
                ((*d).clone(), narrowed)
            })
            .collect();
        // The positive `FunctionAnyArity(R)` virtual arrows at this arity,
        // mirroring the negative ones assembled just below.
        for r in &pos_any_arity_ranges {
            pos_owned.push((vec![any_ty; *arity], *r));
        }
        let pos_refs: Vec<(&Vec<Type>, Type)> = pos_owned.iter().map(|(d, r)| (d, *r)).collect();

        // For neg, FunctionAnyArity(R_neg) at this arity contributes a
        // neg constraint covering "values whose range is in R_neg" at
        // arity k. In Castagna terms this is `(any^k -> R_neg)` (the
        // arrow whose domain accepts everything and range is bounded).
        let mut neg_owned: Vec<(Vec<Type>, Type)> =
            Vec::with_capacity(neg_arrows.len() + neg_any_arity_ranges.len());
        for (d, r) in &neg_arrows {
            neg_owned.push(((*d).clone(), *r));
        }
        for r in &neg_any_arity_ranges {
            neg_owned.push((vec![any_ty; *arity], *r));
        }
        let neg_refs: Vec<(&Vec<Type>, Type)> = neg_owned.iter().map(|(d, r)| (d, *r)).collect();

        if !frisch_arrows_empty(ctx, &pos_refs, &neg_refs, assumptions, current_module) {
            return false;
        }
    }

    // Per-arity buckets are all empty (or absent). If pos has concrete
    // arrows -- even alongside FunctionAny / FunctionAnyArity -- the
    // value is constrained to those concrete arities, and the
    // narrowed-by-ceiling per-arity Frisch check is authoritative.
    // FunctionAny / FunctionAnyArity in pos only contribute additional
    // arities to the witness search when there are NO concrete pos
    // arrows.
    if !pos_by_arity.is_empty() {
        return true;
    }

    // No concrete pos arrows. Check the FunctionAny / FunctionAnyArity
    // residue at "all-arities" with neg also covering at those arities.
    if !has_function_any_pos && pos_any_arity_ranges.is_empty() {
        // No positive function constraint at all -- defer to the outer
        // cross-kind shape (caller's check).
        return false;
    }

    // At an arity outside the fixed negative buckets, each negative
    // constrains the entire range. A mixed-result function can escape
    // every such constraint by returning a value outside each in turn.
    neg_any_arity_ranges.iter().any(|&range| {
        is_subtype_with_assumptions(ctx, pos_range_ceiling, range, assumptions, current_module)
    })
}

/// Set difference via intersection with the complement.
fn bdd_diff(ctx: &TypeCtx, a: Type, b: Type) -> Type {
    let nb = crate::bdd::apply::bdd_not(ctx, b);
    crate::bdd::apply::bdd_and(ctx, a, nb)
}

/// Frisch tally rule for `(⋂ pos) \ (⋃ neg)`.
///
/// Castagna's set-theoretic foundation: `Function(A, B) <: Function(C,
/// D)` iff `C <: A` (contravariant input) AND `B <: D` (covariant
/// output). The line `(⋂_{i∈P} A_i→B_i) ∧ ¬(⋃_{j∈N} C_j→D_j)` is empty
/// iff `(⋂P) ≤ (⋃N)`, decided by the canonical multi-line emptiness rule
/// (Petrucciani et al., TYPES 2018, Lemma A.1; originally Frisch–Castagna–
/// Benzaken JACM 2008, Lemma 6.8):
///
/// ```text
///   ⋂_{i∈P} (A_i→B_i)  ≤  ⋃_{j∈N} (C_j→D_j)
///     ⇔
///   ∃ j_0 ∈ N .
///       C_{j_0} ≤ ⋃_{i∈P} A_i                               (cond 1)
///     ∧ ∀ I' ⊊ P .
///         ( C_{j_0} ≤ ⋃_{i∈I'} A_i ) ∨ ( ⋂_{i∈P\I'} B_i ≤ D_{j_0} )
///                                                            (cond 2)
/// ```
///
/// On top of the witness rule, the line is also empty if `⋂P` is already
/// empty as a function shape (Lemma A.5 specialisation): some non-empty
/// `S ⊆ P` has non-empty positive-only domain and empty joint range.
///
/// **n-ary arrows.** Each `A_i` is a tuple of input types; domain
/// containment uses product-set semantics, so each arrow's input list is
/// encoded as a `tuple` (the bare component type for arity 1).
///
/// **Space bound.** Subsets are visited depth-first while carrying only the
/// aggregate for the current path. Traversal state is
/// `O(|P| * arity + |N|)`, excluding the `TypeCtx` arena and operation
/// caches, rather than one `Type` entry for every subset. Beyond
/// `FRISCH_LIVE_N_CAP` live positive arrows the exponential-time enumeration
/// is skipped and the line is conservatively reported non-empty, preserving
/// outer-emptiness soundness.
///
/// References:
/// - Petrucciani, Castagna, Ancona, Zucca. *Semantic Subtyping for
///   Non-Strict Languages*. TYPES 2018. Appendix A, Lemmas A.1, A.4, A.5.
/// - Frisch, Castagna, Benzaken. *Semantic Subtyping*. JACM 55(4), 2008.
fn frisch_arrows_empty(
    ctx: &TypeCtx,
    pos: &[(&Vec<Type>, Type)],
    neg: &[(&Vec<Type>, Type)],
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    let n = pos.len();
    if n == 0 {
        // Negative-only: cannot decide emptiness purely from negatives
        // without polymorphism. Conservatively non-empty.
        return false;
    }

    // Pre-filter to "live" arrows: an arrow with an empty input drops out
    // of the intersection.
    let mut live: Vec<usize> = Vec::with_capacity(n);
    for (i, (d, _)) in pos.iter().enumerate() {
        let any_arg_empty = d
            .iter()
            .any(|t| is_empty_with_assumptions(ctx, *t, assumptions, current_module));
        if !any_arg_empty {
            live.push(i);
        }
    }
    let live_n = live.len();
    // The canonical rule is exponential in the number of live positive
    // arrows. Beyond this cap, preserve soundness by giving up precision
    // instead of beginning an impractical search.
    const FRISCH_LIVE_N_CAP: usize = 24;
    if live_n > FRISCH_LIVE_N_CAP {
        return false;
    }

    // The bucket fixes the arity even if all positive arrows are
    // vacuous. In that case the domain union is empty and only a
    // negative arrow with an empty domain can cover the bucket.
    let arity = pos[0].0.len();
    let any = ctx.any();
    let none = ctx.none();
    // input-tuple encoding: arity 1 uses the bare component type so
    // unions use the BDD's exact union semantics; arity >= 2 wraps into a
    // tuple for product-set semantics.
    let arity1 = arity == 1;
    let mut input_tuples: Vec<Type> = Vec::with_capacity(live_n);
    for &li in &live {
        let (d, _) = &pos[li];
        if arity1 {
            input_tuples.push(d[0]);
        } else {
            input_tuples.push(ctx.tuple((*d).clone()));
        }
    }
    let encode_input =
        |ctx: &TypeCtx, d: &Vec<Type>| -> Type { if arity1 { d[0] } else { ctx.tuple(d.clone()) } };

    // Phase 1: positive-only emptiness (Lemma A.5 specialisation).
    // Phase 1.5: single-negative coverage in the contravariant form.
    // One domain vector per selected-arrow depth. The search overwrites the
    // next layer before descending, so no subset-sized table or per-subset
    // allocation is needed.
    let mut domain_scratch = vec![vec![any; arity]; live_n + 1];
    match positive_subsets_empty(
        ctx,
        pos,
        neg,
        &live,
        assumptions,
        current_module,
        0,
        0,
        any,
        &mut domain_scratch,
    ) {
        Some(true) => return true,
        // A subset walk that reached the unfolding limit has not decided
        // anything: an undecided domain must not be read as inhabited,
        // or a vacuous domain would let a later range check claim an
        // emptiness no function refutes. Give up (the caller reads the
        // conservative non-empty answer).
        None => return false,
        Some(false) => {}
    }

    // Phase 2: canonical Lemma A.1 witness search.
    let domain_union_full = input_tuples.iter().fold(none, |acc, input| {
        crate::bdd::apply::bdd_or(ctx, acc, *input)
    });
    let neg_inputs: Vec<Type> = neg
        .iter()
        .map(|(domain, _)| encode_input(ctx, domain))
        .collect();
    let mut possible_witnesses: Vec<bool> = Vec::with_capacity(neg_inputs.len());
    for input in &neg_inputs {
        let possible = is_subtype_with_assumptions(
            ctx,
            *input,
            domain_union_full,
            assumptions,
            current_module,
        );
        if ctx.bdd_unfold_gave_up.get() {
            // The coverage proof reached the unfolding limit; discarding
            // the witness on an undecided answer could report the line
            // empty. Give up with the conservative non-empty answer.
            return false;
        }
        possible_witnesses.push(possible);
    }

    if possible_witnesses.iter().any(|possible| *possible) {
        retain_frisch_witnesses(
            ctx,
            pos,
            neg,
            &live,
            &input_tuples,
            &neg_inputs,
            assumptions,
            current_module,
            0,
            0,
            none,
            any,
            &mut possible_witnesses,
        );
        // A witness-retention proof that hit the unfolding limit may have
        // discarded witnesses undecidedly, so its result is only trusted
        // when every proof inside decided.
        if ctx.bdd_unfold_gave_up.get() {
            return false;
        }
    }
    possible_witnesses.into_iter().any(|possible| possible)
}

/// Visit each non-empty positive-arrow subset once.
///
/// `domain_scratch[depth]` is the component-wise domain intersection for the
/// currently selected subset. If adding an arrow makes that domain empty, all
/// supersets on that branch are also empty and can be skipped.
///
/// Returns `Some(true)` when a subset proves the line empty,
/// `Some(false)` when every subset was refuted by decided proofs, and
/// `None` when a domain proof reached the unfolding limit
/// (`bdd_unfold_gave_up`): an undecided domain must not be read as
/// inhabited, or a vacuous domain would let the range check claim an
/// emptiness no function refutes.
#[allow(clippy::too_many_arguments)]
fn positive_subsets_empty(
    ctx: &TypeCtx,
    pos: &[(&Vec<Type>, Type)],
    neg: &[(&Vec<Type>, Type)],
    live: &[usize],
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
    start: usize,
    depth: usize,
    range: Type,
    domain_scratch: &mut [Vec<Type>],
) -> Option<bool> {
    for live_index in start..live.len() {
        let (domain, arrow_range) = &pos[live[live_index]];
        let domain_empty = {
            let (completed, remaining) = domain_scratch.split_at_mut(depth + 1);
            let current = &completed[depth];
            let next = &mut remaining[0];
            for (output, (left, right)) in next.iter_mut().zip(current.iter().zip(domain.iter())) {
                *output = bdd_and(ctx, *left, *right);
            }
            let any_empty = next.iter().any(|component| {
                is_empty_with_assumptions(ctx, *component, assumptions, current_module)
            });
            if ctx.bdd_unfold_gave_up.get() {
                return None;
            }
            any_empty
        };
        if domain_empty {
            continue;
        }

        let next_range = bdd_and(ctx, range, *arrow_range);
        if is_empty_with_assumptions(ctx, next_range, assumptions, current_module) {
            return Some(true);
        }
        let domain = &domain_scratch[depth + 1];
        let covered_by_negative = neg.iter().any(|(negative_domain, negative_range)| {
            negative_domain
                .iter()
                .zip(domain)
                .all(|(negative, positive)| {
                    is_subtype_with_assumptions(
                        ctx,
                        *negative,
                        *positive,
                        assumptions,
                        current_module,
                    )
                })
                && is_subtype_with_assumptions(
                    ctx,
                    next_range,
                    *negative_range,
                    assumptions,
                    current_module,
                )
        });
        if covered_by_negative {
            return Some(true);
        }
        match positive_subsets_empty(
            ctx,
            pos,
            neg,
            live,
            assumptions,
            current_module,
            live_index + 1,
            depth + 1,
            next_range,
            domain_scratch,
        ) {
            Some(true) => return Some(true),
            None => return None,
            Some(false) => {}
        }
    }
    Some(false)
}

/// Apply Lemma A.1 condition 2 to every proper positive-arrow subset.
///
/// Each recursive branch carries the union of included domains and the
/// intersection of excluded ranges. Candidate negative witnesses are
/// discarded monotonically, so all negatives share one subset walk.
#[allow(clippy::too_many_arguments)]
fn retain_frisch_witnesses(
    ctx: &TypeCtx,
    pos: &[(&Vec<Type>, Type)],
    neg: &[(&Vec<Type>, Type)],
    live: &[usize],
    input_tuples: &[Type],
    neg_inputs: &[Type],
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
    index: usize,
    included: usize,
    domain_union: Type,
    complement_range: Type,
    possible: &mut [bool],
) {
    if !possible.iter().any(|candidate| *candidate) {
        return;
    }
    if index == live.len() {
        // Condition 2 quantifies over proper subsets only.
        if included == live.len() {
            return;
        }
        for (candidate, (negative_input, (_, negative_range))) in
            possible.iter_mut().zip(neg_inputs.iter().zip(neg.iter()))
        {
            if !*candidate {
                continue;
            }
            let domain_covers = is_subtype_with_assumptions(
                ctx,
                *negative_input,
                domain_union,
                assumptions,
                current_module,
            );
            if domain_covers {
                continue;
            }
            *candidate = is_subtype_with_assumptions(
                ctx,
                complement_range,
                *negative_range,
                assumptions,
                current_module,
            );
        }
        return;
    }

    // Current arrow belongs to I'.
    retain_frisch_witnesses(
        ctx,
        pos,
        neg,
        live,
        input_tuples,
        neg_inputs,
        assumptions,
        current_module,
        index + 1,
        included + 1,
        crate::bdd::apply::bdd_or(ctx, domain_union, input_tuples[index]),
        complement_range,
        possible,
    );

    // Current arrow belongs to P \\ I'. The callee returns immediately
    // when no candidates remain, so skip building the exclusion-side
    // range intersection for that case.
    if possible.iter().any(|candidate| *candidate) {
        let (_, range) = pos[live[index]];
        retain_frisch_witnesses(
            ctx,
            pos,
            neg,
            live,
            input_tuples,
            neg_inputs,
            assumptions,
            current_module,
            index + 1,
            included,
            domain_union,
            bdd_and(ctx, complement_range, range),
            possible,
        );
    }
}

// ---------------------------------------------------------------------
// Map kind
// ---------------------------------------------------------------------

fn check_map_kind(
    ctx: &TypeCtx,
    line: &Line,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    let empty = |t| is_empty_with_assumptions(ctx, t, assumptions, current_module);
    let mut merged = None;
    for atom in &line.positive {
        let AtomKind::Map(shape) = atom else { continue };
        if shape.required.iter().any(|&(_, value)| empty(value)) {
            return true;
        }
        let Some(fields) = singleton_map_fields(ctx, shape) else {
            continue;
        };
        merged = match merged {
            None => Some((fields, shape.rest)),
            Some((left, rest)) => {
                let Some(fields) = merge_map_fields(ctx, left, rest, fields, shape.rest, &empty)
                else {
                    return true;
                };
                let rest = rest
                    .zip(shape.rest)
                    .map(|((ka, va), (kb, vb))| (bdd_and(ctx, ka, kb), bdd_and(ctx, va, vb)));
                Some((fields, rest))
            }
        };
    }

    // Compare the supported shapes by key, independent of field order.
    // Identical broad or overlapping shapes are handled by atom_subset.
    merged.is_some_and(|(fields, rest)| {
        line.negative.iter().any(|atom| {
            matches!(atom, AtomKind::Map(shape) if shape.rest == rest
                && singleton_map_fields(ctx, shape).is_some_and(|neg| neg == fields))
        })
    })
}

type MapFields = std::collections::BTreeMap<Type, (bool, Type)>;

/// Admit distinct singleton fields. Broad or overlapping associations
/// require reasoning about association precedence and key partitions.
fn singleton_map_fields(ctx: &TypeCtx, shape: &MapShape) -> Option<MapFields> {
    let mut fields = MapFields::new();
    for (entries, required) in [(&shape.required, true), (&shape.optional, false)] {
        for &(key, value) in entries {
            if !ctx.is_singleton_map_key(key) || fields.insert(key, (required, value)).is_some() {
                return None;
            }
        }
    }
    Some(fields)
}

fn merge_map_fields(
    ctx: &TypeCtx,
    mut left: MapFields,
    left_rest: Option<(Type, Type)>,
    right: MapFields,
    right_rest: Option<(Type, Type)>,
    empty: &impl Fn(Type) -> bool,
) -> Option<MapFields> {
    let rest_value = |key, rest: Option<(Type, Type)>| match rest {
        Some((domain, value)) if !empty(bdd_and(ctx, key, domain)) => value,
        _ => ctx.none(),
    };
    for (&key, (required, value)) in &mut left {
        let (other_required, other_value) = right
            .get(&key)
            .copied()
            .unwrap_or_else(|| (false, rest_value(key, right_rest)));
        *required |= other_required;
        *value = bdd_and(ctx, *value, other_value);
        if *required && empty(*value) {
            return None;
        }
    }
    for (key, (required, value)) in right {
        if let std::collections::btree_map::Entry::Vacant(field) = left.entry(key) {
            let value = bdd_and(ctx, value, rest_value(key, left_rest));
            if required && empty(value) {
                return None;
            }
            field.insert((required, value));
        }
    }
    Some(left)
}

// ---------------------------------------------------------------------
// Unified list kind: EmptyList / Cons / ProperList (D-LATTICE-2)
// ---------------------------------------------------------------------

fn check_list_kind(
    ctx: &TypeCtx,
    line: &Line,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    // ImproperList(H, T) = mu X. T | Cons(H, X) is a recursive atom. When
    // it appears in the line (either polarity) the proper-list-only
    // reasoning below does not model the custom termination, so route the
    // whole line through the unfold-and-delegate handler. The common case
    // (no improper lists) keeps the original path untouched.
    let has_improper = line
        .positive
        .iter()
        .chain(line.negative.iter())
        .any(|a| matches!(a, AtomKind::ImproperList(_)));
    if has_improper {
        return check_list_kind_with_improper(ctx, line, assumptions, current_module);
    }

    let mut has_empty_list = false;
    let mut conses: Vec<(Type, Type)> = Vec::new();
    let mut proper_lists: Vec<Type> = Vec::new();
    for p in &line.positive {
        match p {
            AtomKind::EmptyList => has_empty_list = true,
            AtomKind::Cons(h, t) => conses.push((*h, *t)),
            AtomKind::ProperList(e) => proper_lists.push(*e),
            _ => {}
        }
    }

    // EmptyList together with any Cons forces the line empty.
    if has_empty_list && !conses.is_empty() {
        return true;
    }

    if !has_empty_list && conses.is_empty() && proper_lists.is_empty() {
        return false;
    }

    if has_empty_list && conses.is_empty() {
        for n in &line.negative {
            match n {
                AtomKind::EmptyList => return true,
                AtomKind::ProperList(_) => return true,
                _ => {}
            }
        }
        return false;
    }

    // At least one Cons or ProperList positive.
    let (mut head_acc, mut tail_acc) = if conses.is_empty() {
        (ctx.any(), ctx.any())
    } else {
        let mut head = conses[0].0;
        let mut tail = conses[0].1;
        for (h, t) in &conses[1..] {
            head = bdd_and(ctx, head, *h);
            tail = bdd_and(ctx, tail, *t);
        }
        (head, tail)
    };

    if !proper_lists.is_empty() {
        let mut e_acc = proper_lists[0];
        for e in &proper_lists[1..] {
            e_acc = bdd_and(ctx, e_acc, *e);
        }
        if !conses.is_empty() {
            head_acc = bdd_and(ctx, head_acc, e_acc);
            let tail_pl = ctx.proper_list(e_acc);
            tail_acc = bdd_and(ctx, tail_acc, tail_pl);
        }
    }

    if !conses.is_empty() {
        if is_empty_with_assumptions(ctx, head_acc, assumptions, current_module) {
            return true;
        }
        if is_empty_with_assumptions(ctx, tail_acc, assumptions, current_module) {
            return true;
        }
    }

    for n in &line.negative {
        match n {
            AtomKind::Cons(nh, nt)
                if !conses.is_empty()
                    && is_subtype_with_assumptions(
                        ctx,
                        head_acc,
                        *nh,
                        assumptions,
                        current_module,
                    )
                    && is_subtype_with_assumptions(
                        ctx,
                        tail_acc,
                        *nt,
                        assumptions,
                        current_module,
                    ) =>
            {
                return true;
            }
            AtomKind::ProperList(ne) => {
                if conses.is_empty() && !proper_lists.is_empty() {
                    let mut e_acc = proper_lists[0];
                    for e in &proper_lists[1..] {
                        e_acc = bdd_and(ctx, e_acc, *e);
                    }
                    if is_subtype_with_assumptions(ctx, e_acc, *ne, assumptions, current_module) {
                        return true;
                    }
                }
                if !conses.is_empty() {
                    let neg_pl = ctx.proper_list(*ne);
                    if is_subtype_with_assumptions(ctx, head_acc, *ne, assumptions, current_module)
                        && is_subtype_with_assumptions(
                            ctx,
                            tail_acc,
                            neg_pl,
                            assumptions,
                            current_module,
                        )
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }

    // ProperList(E) is the recursive type `EmptyList | Cons(E,
    // ProperList(E))`. A pure ProperList(E) positive with both
    // `~EmptyList` and a `~Cons(NH, NT)` capturing its cons cell shape is
    // empty.
    if conses.is_empty() && !proper_lists.is_empty() {
        let has_neg_empty = line
            .negative
            .iter()
            .any(|n| matches!(n, AtomKind::EmptyList));
        if has_neg_empty {
            let mut e_acc = proper_lists[0];
            for e in &proper_lists[1..] {
                e_acc = bdd_and(ctx, e_acc, *e);
            }
            // An empty merged element set admits no cons cell, so the
            // only candidate value is [] itself; excluded by the
            // negative EmptyList, the line is empty regardless of any
            // negative cons guard.
            if is_empty_with_assumptions(ctx, e_acc, assumptions, current_module) {
                return true;
            }
            let pl_e = ctx.proper_list(e_acc);
            for n in &line.negative {
                if let AtomKind::Cons(nh, nt) = n
                    && is_subtype_with_assumptions(ctx, e_acc, *nh, assumptions, current_module)
                    && is_subtype_with_assumptions(ctx, pl_e, *nt, assumptions, current_module)
                {
                    return true;
                }
            }
        }
    }

    false
}

/// Per-line emptiness when one or more `ImproperList(H, T)` atoms (of
/// either polarity) are present. `ImproperList(H, T)` is the recursive
/// type `mu X. T | Cons(H, X)`: a value is either a terminator drawn
/// from `T` or a cons of `H` onto the same fixpoint (so the atom itself
/// admits bare `T` terminators). The list-shaped wrapper
/// `Cons(H, ImproperList(H, T))` ([`crate::ctx::TypeCtx::improper_list`])
/// is what mirrors OTP's `?nonempty_list(H, T)`: a non-empty spine of
/// `H` elements terminated by a value drawn from `T`.
///
/// Decision: rebuild the line as a BDD, replacing every `ImproperList`
/// atom with one level of its unfold `T | Cons(H, ImproperList(H, T))`,
/// then ask the standard emptiness walk whether the result is empty. The
/// recursive occurrence reintroduced inside the cons branch is cut with
/// an optimistic assume-empty assumption keyed on the `ImproperList`
/// node, mirroring the user-type and proper-list fixpoint handling
/// (`check_user_type_kind` seeds the same assume-empty cut for recursive
/// bodies regardless of polarity). Delegating to `bdd_and` / `bdd_not`
/// lets the intersection / complement machinery split the union and apply
/// De Morgan for negative occurrences for us.
fn check_list_kind_with_improper(
    ctx: &TypeCtx,
    line: &Line,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    // Bound the unfold recursion; if the guard is exhausted, keep the line
    // alive (conservative: report not-provably-empty rather than risk an
    // unsound `true`).
    let Some(_guard) = crate::widening::ExpandDepthGuard::enter(ctx) else {
        return false;
    };

    // Reconstruct the line as a BDD node WITHOUT unfolding (raw atoms).
    // This is the node the unfold's cons branch reproduces when the
    // recursive spine intersects the same way (`Cons(H, IL) ∩ ProperList`
    // collapses to `Cons(H, IL ∩ ProperList)`, whose tail is this very
    // line again). Seeding it assume-empty is the coinductive cut that
    // terminates the recursion -- the same greatest-fixpoint trick
    // `check_user_type_kind` uses, but keyed on the whole line node rather
    // than a body reference.
    let mut line_node = ctx.any();
    for p in &line.positive {
        line_node = bdd_and(ctx, line_node, ctx.positive_atom(p.clone()));
    }
    for n in &line.negative {
        line_node = bdd_and(ctx, line_node, bdd_not(ctx, ctx.positive_atom(n.clone())));
    }

    // Per-recursion-level owned clone of the assumption map. The clone
    // is O(|assumptions|) per `expand_depth` step (default 8, balanced
    // 32 -- see `WideningParams::expand_depth`), so the total cost is
    // O(depth * |assumptions|) on deep improper-list types with large
    // assumption sets. `ExpandDepthGuard` above bounds `depth`; if a
    // realistic consumer benchmark shows the clone overhead dominating
    // here, the readable owned-map shape can be swapped for a
    // persistent / chained map (tracked in the crate's Deferred list).
    let mut rec_assumptions = assumptions.clone();
    rec_assumptions.insert(line_node, true);
    // Also cut every bare ImproperList node, for recurrences where the
    // atom reappears alone (no surrounding intersection).
    for a in line.positive.iter().chain(line.negative.iter()) {
        if matches!(a, AtomKind::ImproperList(_)) {
            rec_assumptions.insert(ctx.positive_atom(a.clone()), true);
        }
    }

    // Rebuild the line BDD with each ImproperList atom replaced by one
    // level of its unfold `T | Cons(H, ImproperList(H, T))`.
    let mut acc = ctx.any();
    for p in &line.positive {
        let pos = match p {
            AtomKind::ImproperList(il) => unfold_improper(ctx, il.head(), il.term()),
            other => ctx.positive_atom(other.clone()),
        };
        acc = bdd_and(ctx, acc, pos);
    }
    for n in &line.negative {
        let pos = match n {
            AtomKind::ImproperList(il) => unfold_improper(ctx, il.head(), il.term()),
            other => ctx.positive_atom(other.clone()),
        };
        acc = bdd_and(ctx, acc, bdd_not(ctx, pos));
    }

    is_empty_with_assumptions(ctx, acc, &rec_assumptions, current_module)
}

/// One level of the `ImproperList(H, T)` atom's recursive unfold:
/// `T | Cons(H, ImproperList(H, T))`. The recursive occurrence is the
/// `ImproperList` atom node itself, which the caller cuts with an
/// assume-empty assumption so the surrounding emptiness walk terminates.
fn unfold_improper(ctx: &TypeCtx, head: Type, term: Type) -> Type {
    let il = ctx.positive_atom(AtomKind::ImproperList(ImproperListAtom::new(head, term)));
    let cons = ctx.cons(head, il);
    ctx.union_pair(term, cons)
}

// ---------------------------------------------------------------------
// Bitstring kind: gcd-based emptiness
// ---------------------------------------------------------------------

/// Bitstring emptiness within one line.
///
/// A line's positive bitstrings intersect to one progression; the line is
/// empty when that progression is empty or a negative subsumes it.
///
/// Conservative limit: coverage by a *union* of residues is not
/// recognised. Negatives are checked one at a time via
/// [`bitstring_subset`], so a family of residues whose progressions
/// jointly cover the positive whole (every length is even or odd, e.g.
/// `bitstring(1, 0)` against `bitstring(2, 0) | bitstring(2, 1)`) stays
/// undecided rather than deciding. Recognising complementary residue
/// pairs would be a new special case in the leaf; instead the answer is
/// recorded as undecided (two or more negatives the positives do not
/// individually fall into) so enclosing subset proofs do not read it as
/// a decided "non-empty" — see the suite's vacuous-arrow regression.
fn check_bitstring_kind(ctx: &TypeCtx, line: &Line) -> bool {
    let mut bits: Vec<(u32, u32)> = Vec::new();
    for p in &line.positive {
        if let AtomKind::Bitstring { unit, base } = p {
            bits.push((*unit, *base));
        }
    }
    if bits.is_empty() {
        return false;
    }
    // Narrow the positives to their intersection. `Empty` decides the
    // line empty; `Unknown` means the intersection exists but has no
    // `(u32, u32)` encoding, so the negative-subset reasoning below
    // cannot run and the line's answer stays undecided.
    let mut acc = bits[0];
    for (u, b) in &bits[1..] {
        match bitstring_intersection(acc.0, acc.1, *u, *b) {
            BitstringInter::NonEmpty(uu, bb) => acc = (uu, bb),
            BitstringInter::Empty => return true,
            BitstringInter::Unknown => {
                ctx.bdd_unfold_gave_up.set(true);
                return false;
            }
        }
    }
    for n in &line.negative {
        if let AtomKind::Bitstring { unit: nu, base: nb } = n
            && bitstring_subset(acc.0, acc.1, *nu, *nb)
        {
            return true;
        }
    }
    // One negative the positives do not fall into leaves a witness, so
    // the line is decided non-empty. Two or more negatives may jointly
    // cover the positives (e.g. even and odd lengths covering every
    // bitstring); the leaf does not decide that, so `false` below is an
    // undecided answer rather than a decided "non-empty".
    let uncovered = line
        .negative
        .iter()
        .filter(|n| match n {
            AtomKind::Bitstring { unit, base } => !bitstring_subset(acc.0, acc.1, *unit, *base),
            _ => false,
        })
        .count();
    if uncovered >= 2 {
        ctx.bdd_unfold_gave_up.set(true);
    }
    false
}

/// Result of intersecting two bitstring progressions.
///
/// `Unknown` means the intersection is non-empty but the result cannot
/// be represented as a `(unit, base)` progression with `u32` parts:
/// either the LCM unit or the smallest common offset exceeds
/// `u32::MAX`. Callers must treat `Unknown` as "not provably empty" (the
/// conservative bias of the lattice) rather than collapse it to
/// `Empty`; that would be unsound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BitstringInter {
    Empty,
    NonEmpty(u32, u32),
    Unknown,
}

/// Intersection of `<<_:b1, _:_*u1>>` and `<<_:b2, _:_*u2>>`.
///
/// Bitstrings describe the set of bit-lengths `{b + k*u | k >= 0}`. Their
/// intersection is non-empty iff the two arithmetic progressions share a
/// common element; when non-empty it is another `(unit, base)` progression
/// with `unit' = lcm(u1, u2)` and `base'` the smallest common element.
///
/// Returns `Empty` when the two progressions provably share no element
/// (the GCD-base-alignment check fails), `NonEmpty(u, b)` with a concrete
/// witness when the result fits the `(u32, u32)` shape, and `Unknown`
/// when the intersection is non-empty but the result cannot be
/// represented as a `(u32, u32)` progression (see [`BitstringInter`]).
/// The lattice's emptiness checks must treat `Unknown` as "not provably
/// empty"; collapsing it to `Empty` is unsound (the integer-valued
/// intersection still exists beyond u32 range).
fn bitstring_intersection(u1: u32, b1: u32, u2: u32, b2: u32) -> BitstringInter {
    if u1 == 0 && u2 == 0 {
        return if b1 == b2 {
            BitstringInter::NonEmpty(0, b1)
        } else {
            BitstringInter::Empty
        };
    }
    if u1 == 0 {
        return if b1 >= b2 && (b1 - b2).is_multiple_of(u2.max(1)) {
            BitstringInter::NonEmpty(0, b1)
        } else {
            BitstringInter::Empty
        };
    }
    if u2 == 0 {
        return if b2 >= b1 && (b2 - b1).is_multiple_of(u1.max(1)) {
            BitstringInter::NonEmpty(0, b2)
        } else {
            BitstringInter::Empty
        };
    }
    let g = gcd(u1, u2);
    let diff = (b1 as i64) - (b2 as i64);
    if !(diff.unsigned_abs() as u32).is_multiple_of(g) {
        return BitstringInter::Empty;
    }
    // Solve via extended Euclidean / CRT in O(log(u1+u2)). We want the
    // smallest `bs >= max(b1, b2)` with `bs = b1 (mod u1)` and
    // `bs = b2 (mod u2)`.
    let lcm_u64 = (u1 as u64 / g as u64) * u2 as u64;
    if lcm_u64 > u32::MAX as u64 {
        // The GCD check above already certified the progressions share
        // a common element; we just cannot encode the resulting unit in
        // u32. Conservative non-empty.
        return BitstringInter::Unknown;
    }
    let lcm = lcm_u64 as u32;
    let m = (u2 / g) as i64;
    let (x, _y) = ext_gcd(u1 as i64, u2 as i64);
    let rhs = (b2 as i64 - b1 as i64) / (g as i64);
    let m128 = m as i128;
    let mut t = ((rhs as i128 % m128) * (x as i128 % m128)) % m128;
    if t < 0 {
        t += m128;
    }
    // Keep intermediate arithmetic in i128: t can be up to m-1 (bounded
    // by u32::MAX) and u1 is u32, so t * u1 can reach ~(u32::MAX)^2
    // (~1.8e19), which overflows i64. The final bounds check on bs
    // brings us back to u32 range.
    let lcm_i = lcm as i128;
    let mut bs = b1 as i128 + t * (u1 as i128);
    let start = b1.max(b2) as i128;
    if bs < start {
        let delta = start - bs;
        let bump = (delta + lcm_i - 1) / lcm_i;
        bs += bump * lcm_i;
    }
    if bs < 0 || bs > u32::MAX as i128 {
        // Smallest common offset itself doesn't fit u32. The
        // intersection still exists at higher integer values.
        return BitstringInter::Unknown;
    }
    BitstringInter::NonEmpty(lcm, bs as u32)
}

/// Extended Euclidean algorithm. Returns `(x, y)` such that
/// `a*x + b*y = gcd(a, b)`.
fn ext_gcd(a: i64, b: i64) -> (i64, i64) {
    let (mut old_r, mut r) = (a, b);
    let (mut old_x, mut x) = (1i64, 0i64);
    let (mut old_y, mut y) = (0i64, 1i64);
    while r != 0 {
        let q = old_r / r;
        let new_r = old_r - q * r;
        old_r = r;
        r = new_r;
        let new_x = old_x - q * x;
        old_x = x;
        x = new_x;
        let new_y = old_y - q * y;
        old_y = y;
        y = new_y;
    }
    (old_x, old_y)
}

/// `<<_:b1, _:_*u1>>` is a subset of `<<_:b2, _:_*u2>>` iff every length
/// `b1 + k*u1` (k >= 0) equals some `b2 + j*u2` (j >= 0).
fn bitstring_subset(u1: u32, b1: u32, u2: u32, b2: u32) -> bool {
    if u2 == 0 {
        return u1 == 0 && b1 == b2;
    }
    if b1 < b2 {
        return false;
    }
    if !(b1 - b2).is_multiple_of(u2) {
        return false;
    }
    if u1 == 0 {
        return true;
    }
    u1.is_multiple_of(u2)
}

fn gcd(a: u32, b: u32) -> u32 {
    let mut x = a;
    let mut y = b;
    while y != 0 {
        let t = y;
        y = x % y;
        x = t;
    }
    x.max(1)
}

// ---------------------------------------------------------------------
// UserType / Opaque kinds
// ---------------------------------------------------------------------

fn check_user_type_kind(
    ctx: &TypeCtx,
    line: &Line,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    let mut user: Vec<(&TypeRef, &NamedTypeArgs)> = Vec::new();
    for p in &line.positive {
        if let AtomKind::UserType(r, args) = p {
            user.push((r, args));
        }
    }
    // Resolve bodies via the ctx body table and decide emptiness with the
    // resolved body intersected against the rest of the line. Also fires
    // when there are only negative UserType atoms.
    let has_neg_user = line
        .negative
        .iter()
        .any(|n| matches!(n, AtomKind::UserType(_, _)));
    if (!user.is_empty() || has_neg_user)
        && let Some(empty) = user_types_empty(
            ctx,
            &user,
            &line.positive,
            &line.negative,
            assumptions,
            current_module,
        )
    {
        return empty;
    }
    false
}

/// Decide emptiness for a line whose atoms include `UserType` references,
/// by expanding their bodies through the ctx body table. Returns
/// `Some(true)` if the line can be proven empty via body expansion,
/// `Some(false)` if proven non-empty, `None` when no body table is active.
///
/// For recursive user types the body's BDD references the type itself; an
/// optimistic fixpoint assumes each `UserType` reference empty, then asks
/// whether the body's BDD is empty under that assumption.
fn user_types_empty(
    ctx: &TypeCtx,
    user: &[(&TypeRef, &NamedTypeArgs)],
    positive: &[AtomKind],
    negative: &[AtomKind],
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> Option<bool> {
    if ctx.no_active_body() {
        // Without a body table every reference here is unresolved, so
        // the answer is undecided, not a decided "not empty".
        ctx.bdd_unfold_gave_up.set(true);
        return None;
    }
    // `expand_depth` cap on recursive body unfolding; `None` keeps the
    // line alive structurally (conservative). A refused entry records
    // the give-up in the flag.
    let _expand_guard = crate::widening::ExpandDepthGuard::enter(ctx)?;
    let mut acc = ctx.any();
    let mut user_atom_types: Vec<Type> = Vec::new();
    for (r, args) in user {
        let Some(body) = ctx.resolve_user_type(r, args.len()) else {
            // An unresolvable body leaves the line undecided.
            ctx.bdd_unfold_gave_up.set(true);
            return None;
        };
        let substituted = if args.is_empty() {
            body
        } else {
            crate::bdd::substitute::substitute_params_at_indices(ctx, body, args)
        };
        let atom_t = ctx.positive_atom(AtomKind::UserType((*r).clone(), (*args).clone()));
        user_atom_types.push(atom_t);
        acc = bdd_and(ctx, acc, substituted);
    }
    // Intersect the other (non-UserType) positives so the body collides
    // with the line's other constraints.
    for p in positive {
        if matches!(p, AtomKind::UserType(_, _)) {
            continue;
        }
        let positive_atom = ctx.positive_atom(p.clone());
        acc = bdd_and(ctx, acc, positive_atom);
    }
    for n in negative {
        match n {
            AtomKind::UserType(nr, nargs) => {
                if let Some(neg_body) = ctx.resolve_user_type(nr, nargs.len()) {
                    let substituted = if nargs.is_empty() {
                        neg_body
                    } else {
                        crate::bdd::substitute::substitute_params_at_indices(ctx, neg_body, nargs)
                    };
                    let neg = bdd_not(ctx, substituted);
                    acc = bdd_and(ctx, acc, neg);
                }
            }
            other => {
                let positive_atom = ctx.positive_atom(other.clone());
                let neg = bdd_not(ctx, positive_atom);
                acc = bdd_and(ctx, acc, neg);
            }
        }
    }
    let mut new_assumptions = assumptions.clone();
    for at in &user_atom_types {
        new_assumptions.insert(*at, true);
    }
    Some(is_empty_with_assumptions(
        ctx,
        acc,
        &new_assumptions,
        current_module,
    ))
}

/// Per-line emptiness for `Opaque` positives.
///
/// In-module opaques are substituted with their bodies at the entry of
/// [`is_empty_with_assumptions`], so by the time this check runs the line
/// only carries out-of-module opaques (or in-module opaques whose bodies
/// were unavailable, the conservative fallback). Out-of-module opaques
/// keep the nominal view: distinct opaque identities in positives are
/// disjoint; matching identities fall back to component-wise emptiness on
/// the type arguments.
fn check_opaque_kind(
    ctx: &TypeCtx,
    line: &Line,
    assumptions: &HashMap<Type, bool>,
    _current_module: Option<&ModuleRef>,
) -> bool {
    let mut opaque: Vec<(&TypeRef, &[Type])> = Vec::new();
    for p in &line.positive {
        if let AtomKind::Opaque(r, args) = p {
            opaque.push((r, args));
        }
    }
    if opaque.len() >= 2 {
        let (first_ref, first_args) = opaque[0];
        if opaque
            .iter()
            .any(|(r, args)| *r != first_ref || args.len() != first_args.len())
        {
            return true;
        }
        let arity = first_args.len();
        let mut merged: Vec<Type> = (0..arity).map(|_| ctx.any()).collect();
        for (_, args) in &opaque {
            for (i, t) in args.iter().enumerate() {
                merged[i] = bdd_and(ctx, merged[i], *t);
            }
        }
        if merged
            .iter()
            .any(|c| is_empty_with_assumptions(ctx, *c, assumptions, None))
        {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------
// Subtype helper used by per-kind checks
// ---------------------------------------------------------------------

pub(crate) fn is_subtype_with_assumptions(
    ctx: &TypeCtx,
    a: Type,
    b: Type,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    let neg_b = bdd_not(ctx, b);
    let inter = bdd_and(ctx, a, neg_b);
    is_empty_with_assumptions(ctx, inter, assumptions, current_module)
}

// ---------------------------------------------------------------------
// Top-kind partition + atom-level subset
// ---------------------------------------------------------------------

/// Decide whether atom `a`'s value-set is a subset of atom `b`'s
/// value-set. Used to spot positive-vs-negative subsumption per line.
fn atom_subset(a: &AtomKind, b: &AtomKind) -> bool {
    use AtomKind as A;
    if cmp_atom(a, b) == std::cmp::Ordering::Equal {
        return true;
    }
    match (a, b) {
        (A::AtomLit(_), A::AtomAny) => true,
        (A::AtomLit(x), A::AtomLit(y)) => x == y,

        (A::IntRange(x), A::IntRange(y)) => int_range_contains(*y, *x),
        (A::FloatLit(_), A::Float) => true,

        (A::Tuple(_), A::TupleAny) => true,

        (A::EmptyList, A::ProperList(_)) => true,

        (A::Function(_, _), A::FunctionAny) => true,
        (A::FunctionAnyArity(_), A::FunctionAny) => true,

        (A::Bitstring { unit: u1, base: b1 }, A::Bitstring { unit: u2, base: b2 }) => {
            bitstring_subset(*u1, *b1, *u2, *b2)
        }

        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::kind::FloatLit;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn independent_named_type_args_intern_same_canonical_atom_handles(
            raw_args in prop::collection::vec(0usize..5, 0..65),
        ) {
            let ctx = TypeCtx::new();
            let palette = [
                ctx.none(),
                ctx.any(),
                ctx.integer(),
                ctx.atom_any(),
                ctx.boolean(),
            ];
            let owned_args: Vec<Type> =
                raw_args.into_iter().map(|index| palette[index]).collect();
            let user_ref = TypeRef::new(
                ModuleRef::erlang("shared_args"),
                "user".parse().unwrap(),
                owned_args.len() as u32,
            );
            let opaque_ref = TypeRef::new(
                ModuleRef::erlang("shared_args"),
                "opaque".parse().unwrap(),
                owned_args.len() as u32,
            );

            // The public Vec-accepting constructor and an independently
            // converted payload must intern to the exact same canonical
            // handle, not merely equivalent types. This pins content-based
            // Eq/Hash independently of Arc allocation identity.
            let public_user = ctx.user_type(user_ref.clone(), owned_args.clone());
            let direct_user = ctx.positive_atom(AtomKind::UserType(
                user_ref,
                NamedTypeArgs::from(owned_args.clone()),
            ));
            prop_assert_eq!(direct_user, public_user);

            let public_opaque = ctx.opaque(opaque_ref.clone(), owned_args.clone());
            let direct_opaque = ctx.positive_atom(AtomKind::Opaque(
                opaque_ref,
                NamedTypeArgs::from(owned_args),
            ));
            prop_assert_eq!(direct_opaque, public_opaque);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn mutable_path_walker_matches_snapshot_walker(
            specs in prop::collection::vec(
                (0u8..4, any::<u16>(), any::<u16>()),
                0..100,
            ),
            stop_after in 0usize..24,
        ) {
            let ctx = TypeCtx::new();
            let root = shared_bdd(&ctx, &specs);

            let mut expected_paths = Vec::new();
            let expected = walk_paths_snapshot_reference(&ctx, root, &mut |line| {
                expected_paths.push(line.clone());
                expected_paths.len() <= stop_after
            });
            let mut actual_paths = Vec::new();
            let actual = walk_paths_streaming(&ctx, root, &mut |line| {
                actual_paths.push(line.clone());
                actual_paths.len() <= stop_after
            });

            prop_assert_eq!(actual, expected);
            prop_assert_eq!(actual_paths, expected_paths);
        }
    }

    #[test]
    fn mutable_path_walker_keeps_deep_paths_on_the_heap() {
        let ctx = TypeCtx::new();
        let mut root = ctx.any();
        for _ in 0..20_000 {
            root = ctx.intern(BddNode::Branch {
                atom: AtomKind::AtomAny,
                if_in: root,
                if_out: ctx.none(),
            });
        }

        let mut true_paths = 0;
        assert!(walk_paths_streaming(&ctx, root, &mut |line| {
            true_paths += 1;
            assert_eq!(line.positive.len(), 20_000);
            assert!(line.negative.is_empty());
            true
        }));
        assert_eq!(true_paths, 1);
    }

    fn shared_bdd(ctx: &TypeCtx, specs: &[(u8, u16, u16)]) -> Type {
        let mut nodes = vec![ctx.none(), ctx.any()];
        for (atom, if_in, if_out) in specs {
            let atom = match atom {
                0 => AtomKind::AtomAny,
                1 => AtomKind::IntRange(IntRange {
                    low: IntBound::Value(-4),
                    high: IntBound::Value(4),
                }),
                2 => AtomKind::TupleAny,
                _ => AtomKind::FunctionAny,
            };
            let if_in = nodes[usize::from(*if_in) % nodes.len()];
            let if_out = nodes[usize::from(*if_out) % nodes.len()];
            nodes.push(ctx.intern(BddNode::Branch {
                atom,
                if_in,
                if_out,
            }));
        }
        *nodes.last().expect("constants seed the node list")
    }

    /// The former snapshot-per-branch walker, retained only as a generated
    /// equivalence oracle for visitation order, polarity, and short-circuiting.
    fn walk_paths_snapshot_reference<F>(ctx: &TypeCtx, root: Type, check: &mut F) -> bool
    where
        F: FnMut(&Line) -> bool,
    {
        struct BranchCont {
            snapshot: Line,
            atom: AtomKind,
            out: Type,
        }

        let mut current = Line::default();
        let mut continuations = Vec::new();
        let mut node = root;
        loop {
            match ctx.node(node) {
                BddNode::False => {}
                BddNode::True => {
                    if !check(&current) {
                        return false;
                    }
                }
                BddNode::Branch {
                    atom,
                    if_in,
                    if_out,
                } => {
                    continuations.push(BranchCont {
                        snapshot: current.clone(),
                        atom: atom.clone(),
                        out: if_out,
                    });
                    current.positive.push(atom);
                    node = if_in;
                    continue;
                }
            }

            match continuations.pop() {
                None => break,
                Some(BranchCont {
                    snapshot,
                    atom,
                    out,
                }) => {
                    current = snapshot;
                    current.negative.push(atom);
                    node = out;
                }
            }
        }
        true
    }

    #[test]
    fn atom_lit_contradiction() {
        let ctx = TypeCtx::new();
        let ok = AtomKind::AtomLit("ok".parse().unwrap());
        let err = AtomKind::AtomLit("error".parse().unwrap());
        let line = Line {
            positive: vec![ok, err],
            negative: vec![],
        };
        assert!(line_is_empty(&ctx, &line, &HashMap::new(), None));
    }

    /// A pure proper-list positive whose merged element set is empty
    /// admits no cons cell: once `~[]` excludes the empty list, the line
    /// is empty even though no negative cons guard covers it.
    #[test]
    fn proper_list_with_empty_element_and_excluded_nil_is_empty() {
        let ctx = TypeCtx::new();
        // [E] with E = [integer()] & [atom()]: the merged element set is
        // semantically empty while the outer ProperList stays a live
        // non-canonical handle. The type itself is exactly [].
        let elem = crate::ops::inf(
            &ctx,
            ctx.proper_list(ctx.integer()),
            ctx.proper_list(ctx.atom_any()),
        );
        assert!(!ctx.is_false(elem), "precondition: live list handle");

        // Excluding nil leaves no value: no cons cell can exist and []
        // itself is excluded.
        let t = crate::ops::inf(&ctx, elem, crate::ops::negate(&ctx, ctx.empty_list()));
        assert!(
            crate::ops::is_empty(&ctx, t),
            "an empty element set admits no cons cell and nil is excluded"
        );

        // Control: without excluding nil, [] alone inhabits the type.
        assert!(!crate::ops::is_empty(&ctx, elem));
    }

    /// A reversed (empty) interval in the positive set is a contradiction
    /// on its own, even as the first and only positive operand.
    #[test]
    fn int_range_empty_interval_line_empty() {
        let ctx = TypeCtx::new();
        let reversed = || {
            AtomKind::IntRange(IntRange {
                low: IntBound::Value(5),
                high: IntBound::Value(3),
            })
        };
        let line = Line {
            positive: vec![reversed()],
            negative: vec![],
        };
        assert!(line_is_empty(&ctx, &line, &HashMap::new(), None));

        // It also empties a line it shares with a well-formed range.
        let mixed = Line {
            positive: vec![
                AtomKind::IntRange(IntRange {
                    low: IntBound::Value(0),
                    high: IntBound::Value(2),
                }),
                reversed(),
            ],
            negative: vec![],
        };
        assert!(line_is_empty(&ctx, &mixed, &HashMap::new(), None));
    }

    #[test]
    fn int_range_disjoint_lines_empty() {
        let ctx = TypeCtx::new();
        let lo = AtomKind::IntRange(IntRange {
            low: IntBound::Value(0),
            high: IntBound::Value(5),
        });
        let hi = AtomKind::IntRange(IntRange {
            low: IntBound::Value(10),
            high: IntBound::Value(20),
        });
        let line = Line {
            positive: vec![lo, hi],
            negative: vec![],
        };
        assert!(line_is_empty(&ctx, &line, &HashMap::new(), None));
    }

    /// Float literal comparisons on a line use the canonical `FloatLit`
    /// equality, not raw `f64` comparison: the BDD distinguishes `+0.0`
    /// from `-0.0` as separate literals.
    #[test]
    fn float_lit_signed_zero_lines() {
        let ctx = TypeCtx::new();
        let plus0 = || AtomKind::FloatLit(FloatLit(0.0));
        let minus0 = || AtomKind::FloatLit(FloatLit(-0.0));

        // Two distinct signed-zero positives are a contradiction: no value
        // is both literal `+0.0` and literal `-0.0`.
        let both = Line {
            positive: vec![plus0(), minus0()],
            negative: vec![],
        };
        assert!(line_is_empty(&ctx, &both, &HashMap::new(), None));

        // Positive +0.0 excluding -0.0 is satisfiable: +0.0 itself.
        let exclude_other_zero = Line {
            positive: vec![plus0()],
            negative: vec![minus0()],
        };
        assert!(!line_is_empty(
            &ctx,
            &exclude_other_zero,
            &HashMap::new(),
            None
        ));

        // Same literal on both sides is still a contradiction.
        let exclude_self = Line {
            positive: vec![plus0()],
            negative: vec![plus0()],
        };
        assert!(line_is_empty(&ctx, &exclude_self, &HashMap::new(), None));
    }

    #[test]
    fn float_lit_distinct_lines_empty() {
        let ctx = TypeCtx::new();
        let line = Line {
            positive: vec![
                AtomKind::FloatLit(FloatLit(1.0)),
                AtomKind::FloatLit(FloatLit(2.0)),
            ],
            negative: vec![],
        };
        assert!(line_is_empty(&ctx, &line, &HashMap::new(), None));
    }

    #[test]
    fn bitstring_unit_only_intersection() {
        assert!(matches!(
            bitstring_intersection(8, 0, 16, 0),
            BitstringInter::NonEmpty(_, _)
        ));
        assert_eq!(bitstring_intersection(8, 1, 8, 0), BitstringInter::Empty);
    }

    #[test]
    fn bitstring_gcd_handles_offsets() {
        assert!(matches!(
            bitstring_intersection(4, 3, 6, 7),
            BitstringInter::NonEmpty(_, _)
        ));
    }

    #[test]
    fn bitstring_crt_smallest_common_offset() {
        assert_eq!(
            bitstring_intersection(4, 3, 6, 7),
            BitstringInter::NonEmpty(12, 7)
        );
        assert_eq!(
            bitstring_intersection(15, 0, 21, 0),
            BitstringInter::NonEmpty(105, 0)
        );
        // 6k + 1 = 10j has no integer solution (odd RHS, even LHS).
        assert_eq!(bitstring_intersection(6, 1, 10, 0), BitstringInter::Empty);
    }

    #[test]
    fn bitstring_lcm_overflow_is_unknown_not_empty() {
        // Coprime primes whose product exceeds u32::MAX:
        // 65537 * 65539 = 4_295_098_243 > 2^32 = 4_294_967_296.
        // Both progressions contain 0, so the intersection contains 0
        // (non-empty). The LCM (== product, since coprime) overflows
        // u32 so the witness is unrepresentable -- `Unknown`, never
        // `Empty`.
        assert_eq!(
            bitstring_intersection(65537, 0, 65539, 0),
            BitstringInter::Unknown
        );
    }

    #[test]
    fn frisch_arrows_with_excess_live_arrows_returns_false_not_panic() {
        let ctx = TypeCtx::new();
        let any = ctx.any();
        let domains: Vec<Vec<Type>> = (0..33).map(|_| vec![any]).collect();
        let pos: Vec<(&Vec<Type>, Type)> = domains.iter().map(|d| (d, any)).collect();
        let neg: Vec<(&Vec<Type>, Type)> = vec![];
        let result = frisch_arrows_empty(&ctx, &pos, &neg, &HashMap::new(), None);
        assert!(!result, "over-cap input must report non-empty (false)");
    }

    #[test]
    fn frisch_arrows_at_cap_with_disjoint_domains_report_non_empty() {
        let ctx = TypeCtx::new();
        let any = ctx.any();
        let domains: Vec<Vec<Type>> = (0..24)
            .map(|index| {
                vec![
                    ctx.atom_lit(
                        format!("frisch_domain_{index}")
                            .parse()
                            .expect("valid atom"),
                    ),
                ]
            })
            .collect();
        let pos: Vec<(&Vec<Type>, Type)> = domains.iter().map(|domain| (domain, any)).collect();

        // Every pairwise domain intersection is empty, so the depth-first
        // search prunes after the singleton subsets; the line is still
        // (correctly) reported non-empty.
        assert!(!frisch_arrows_empty(&ctx, &pos, &[], &HashMap::new(), None));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn frisch_streaming_matches_subset_table_reference(
            arity_two in any::<bool>(),
            raw_pos in prop::collection::vec((0u8..5, 0u8..5, 0u8..5), 1..7),
            raw_neg in prop::collection::vec((0u8..5, 0u8..5, 0u8..5), 0..5),
        ) {
            let ctx = TypeCtx::new();
            let palette = [
                ctx.any(),
                ctx.none(),
                ctx.integer(),
                ctx.atom_any(),
                ctx.boolean(),
            ];
            let domains_from = |raw: &[(u8, u8, u8)]| -> Vec<Vec<Type>> {
                raw.iter()
                    .map(|(first, second, _)| {
                        let mut domain = vec![palette[*first as usize]];
                        if arity_two {
                            domain.push(palette[*second as usize]);
                        }
                        domain
                    })
                    .collect()
            };
            let pos_domains = domains_from(&raw_pos);
            let neg_domains = domains_from(&raw_neg);
            let pos: Vec<(&Vec<Type>, Type)> = pos_domains
                .iter()
                .zip(&raw_pos)
                .map(|(domain, (_, _, range))| (domain, palette[*range as usize]))
                .collect();
            let neg: Vec<(&Vec<Type>, Type)> = neg_domains
                .iter()
                .zip(&raw_neg)
                .map(|(domain, (_, _, range))| (domain, palette[*range as usize]))
                .collect();

            let assumptions = HashMap::new();
            prop_assert_eq!(
                frisch_arrows_empty(&ctx, &pos, &neg, &assumptions, None),
                frisch_arrows_empty_table_reference(
                    &ctx,
                    &pos,
                    &neg,
                    &assumptions,
                    None,
                ),
            );
        }
    }

    /// The former exponent-sized implementation, retained only as a
    /// small-input equivalence oracle for the streaming search.
    fn frisch_arrows_empty_table_reference(
        ctx: &TypeCtx,
        pos: &[(&Vec<Type>, Type)],
        neg: &[(&Vec<Type>, Type)],
        assumptions: &HashMap<Type, bool>,
        current_module: Option<&ModuleRef>,
    ) -> bool {
        if pos.is_empty() {
            return false;
        }
        let live: Vec<usize> = pos
            .iter()
            .enumerate()
            .filter_map(|(index, (domain, _))| {
                (!domain.iter().any(|component| {
                    is_empty_with_assumptions(ctx, *component, assumptions, current_module)
                }))
                .then_some(index)
            })
            .collect();
        if live.len() > 24 {
            return false;
        }

        let upper = 1usize << live.len();
        let arity = pos[0].0.len();
        let any = ctx.any();
        let none = ctx.none();
        let arity1 = arity == 1;
        let input_tuples: Vec<Type> = live
            .iter()
            .map(|index| {
                let domain = pos[*index].0;
                if arity1 {
                    domain[0]
                } else {
                    ctx.tuple(domain.clone())
                }
            })
            .collect();
        let encode_input = |domain: &Vec<Type>| {
            if arity1 {
                domain[0]
            } else {
                ctx.tuple(domain.clone())
            }
        };
        let mut ranges = vec![any; upper];
        let mut domains = vec![none; upper];
        for mask in 1..upper {
            let bit = mask.trailing_zeros() as usize;
            let previous = mask & !(1usize << bit);
            ranges[mask] = bdd_and(ctx, ranges[previous], pos[live[bit]].1);
            domains[mask] = crate::bdd::apply::bdd_or(ctx, domains[previous], input_tuples[bit]);
        }

        let mut empty_domain_masks = Vec::new();
        'subset: for (mask, range) in ranges.iter().copied().enumerate().skip(1) {
            for empty in &empty_domain_masks {
                if mask & empty == *empty {
                    continue 'subset;
                }
            }
            let mut domain_components = vec![any; arity];
            for index in 0..live.len() {
                if mask & (1usize << index) == 0 {
                    continue;
                }
                for (component, arrow_component) in
                    domain_components.iter_mut().zip(pos[live[index]].0)
                {
                    *component = bdd_and(ctx, *component, *arrow_component);
                }
            }
            if domain_components.iter().any(|component| {
                is_empty_with_assumptions(ctx, *component, assumptions, current_module)
            }) {
                empty_domain_masks.push(mask);
                continue;
            }
            if is_empty_with_assumptions(ctx, range, assumptions, current_module) {
                return true;
            }
            if neg.iter().any(|(negative_domain, negative_range)| {
                negative_domain
                    .iter()
                    .zip(&domain_components)
                    .all(|(negative, positive)| {
                        is_subtype_with_assumptions(
                            ctx,
                            *negative,
                            *positive,
                            assumptions,
                            current_module,
                        )
                    })
                    && is_subtype_with_assumptions(
                        ctx,
                        range,
                        *negative_range,
                        assumptions,
                        current_module,
                    )
            }) {
                return true;
            }
        }

        let full = upper - 1;
        for (negative_domain, negative_range) in neg {
            let negative_input = encode_input(negative_domain);
            if !is_subtype_with_assumptions(
                ctx,
                negative_input,
                domains[full],
                assumptions,
                current_module,
            ) {
                continue;
            }
            if (0..full).all(|subset| {
                is_subtype_with_assumptions(
                    ctx,
                    negative_input,
                    domains[subset],
                    assumptions,
                    current_module,
                ) || is_subtype_with_assumptions(
                    ctx,
                    ranges[full & !subset],
                    *negative_range,
                    assumptions,
                    current_module,
                )
            }) {
                return true;
            }
        }
        false
    }

    #[test]
    fn frisch_multi_neg_does_not_falsely_empty_split_range() {
        let ctx = TypeCtx::new();
        let any = ctx.any();
        let int = ctx.integer();
        let atom = ctx.atom_any();
        let int_or_atom = ctx.union(vec![int, atom]);
        let pos_d = vec![any];
        let pos = vec![(&pos_d, int_or_atom)];
        let neg_d1 = vec![any];
        let neg_d2 = vec![any];
        let neg = vec![(&neg_d1, int), (&neg_d2, atom)];
        let result = frisch_arrows_empty(&ctx, &pos, &neg, &HashMap::new(), None);
        assert!(!result, "split-range multi-neg case must remain non-empty");
    }

    #[test]
    fn frisch_single_neg_contravariant_subtype_still_empty() {
        let ctx = TypeCtx::new();
        let any = ctx.any();
        let int = ctx.integer();
        let pos_d = vec![any];
        let pos = vec![(&pos_d, int)];
        let neg_d = vec![int];
        let neg = vec![(&neg_d, int)];
        let result = frisch_arrows_empty(&ctx, &pos, &neg, &HashMap::new(), None);
        assert!(
            result,
            "(any->int) <: (int->int) by contravariance; line must be empty"
        );
    }

    #[test]
    fn frisch_single_neg_split_domain_joint_coverage_is_empty() {
        let ctx = TypeCtx::new();
        let int = ctx.integer();
        let bool_t = ctx.boolean();
        let int_or_bool = ctx.union(vec![int, bool_t]);
        let p1_d = vec![int];
        let p2_d = vec![bool_t];
        let pos = vec![(&p1_d, int), (&p2_d, bool_t)];
        let n1_d = vec![int_or_bool];
        let neg = vec![(&n1_d, int_or_bool)];
        let result = frisch_arrows_empty(&ctx, &pos, &neg, &HashMap::new(), None);
        assert!(
            result,
            "intersection forces f: int|bool -> int|bool; ¬(int|bool->int|bool) excludes it"
        );
    }

    #[test]
    fn frisch_single_neg_positive_excess_range_is_non_empty() {
        let ctx = TypeCtx::new();
        let int = ctx.integer();
        let atom = ctx.atom_any();
        let int_or_atom = ctx.union(vec![int, atom]);
        let p1_d = vec![int];
        let pos = vec![(&p1_d, int_or_atom)];
        let n1_d = vec![int];
        let neg = vec![(&n1_d, int)];
        let result = frisch_arrows_empty(&ctx, &pos, &neg, &HashMap::new(), None);
        assert!(
            !result,
            "(int -> int|atom) is not a subtype of (int -> int); line is non-empty"
        );
    }

    #[test]
    fn frisch_single_neg_uncovered_negative_is_non_empty() {
        let ctx = TypeCtx::new();
        let int = ctx.integer();
        let atom = ctx.atom_any();
        let p1_d = vec![int];
        let pos = vec![(&p1_d, int)];
        let n1_d = vec![atom];
        let neg = vec![(&n1_d, int)];
        let result = frisch_arrows_empty(&ctx, &pos, &neg, &HashMap::new(), None);
        assert!(
            !result,
            "negative's domain not covered by positive's; line is non-empty"
        );
    }

    #[test]
    fn frisch_single_neg_empty_domain_negative_is_empty() {
        let ctx = TypeCtx::new();
        let any = ctx.any();
        let none = ctx.none();
        let int = ctx.integer();
        let atom = ctx.atom_any();
        let p1_d = vec![any];
        let pos = vec![(&p1_d, int)];
        let n1_d = vec![none];
        let neg = vec![(&n1_d, atom)];
        let result = frisch_arrows_empty(&ctx, &pos, &neg, &HashMap::new(), None);
        assert!(
            result,
            "negative with empty domain excludes every function; line is empty"
        );
    }

    #[test]
    fn map_field_merge_intersects_optional_values_with_the_other_rest() {
        let ctx = TypeCtx::new();
        let int = ctx.integer();
        let atom = ctx.atom_any();
        let key_a = ctx.atom_lit("a".parse().unwrap());
        let key_b = ctx.atom_lit("b".parse().unwrap());
        let empty = |t| crate::ops::is_empty(&ctx, t);
        let merged = merge_map_fields(
            &ctx,
            MapFields::from([(key_a, (false, int))]),
            Some((atom, int)),
            MapFields::from([(key_b, (false, atom))]),
            Some((atom, atom)),
            &empty,
        )
        .expect("optional fields may be absent");
        assert_eq!(merged.len(), 2);
        for key in [key_a, key_b] {
            let (required, value) = merged[&key];
            assert!(!required);
            assert!(empty(value));
        }
    }
}
