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
use crate::bdd::apply::{bdd_and, bdd_not};
use crate::bdd::node::BddNode;
use crate::bdd::order::cmp_atom;
use crate::ctx::{Type, TypeCtx};
use crate::kind::{AtomKind, ImproperListAtom, IntBound, IntRange, MapShape, NamedTypeArgs};

/// Decide emptiness for a BDD-encoded type.
///
/// `current_module` carries the calling context's module identity for
/// in-module opaque transparency: when a positive `Opaque(M, ...)` atom
/// is observed and `current_module == Some(M)`, the lattice expands the
/// opaque body via the ctx body table so the defining module sees its own
/// opaque values transparently. `None` (or any other module) preserves
/// the conservative always-opaque behaviour.
pub fn is_empty_bdd(ctx: &TypeCtx, t: Type, current_module: Option<&ModuleRef>) -> bool {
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
    //    (it resolves through the body table to an arbitrary kind);
    //    surviving out-of-module `Opaque` atoms are likewise excluded and
    //    handled by `check_opaque_kind`.
    let mut first_kind: Option<TopKind> = None;
    for p in &line.positive {
        if let Some(k) = top_kind(p) {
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
    if positives_disjoint_in_kind(ctx, line, assumptions, current_module) {
        return true;
    }

    false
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
    if check_bitstring_kind(line) {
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
    let mut positive_lits: Vec<&str> = Vec::new();
    let mut has_atom_any = false;
    for p in &line.positive {
        match p {
            AtomKind::AtomLit(s) => positive_lits.push(s.as_str()),
            AtomKind::AtomAny => has_atom_any = true,
            _ => {}
        }
    }
    if positive_lits.len() >= 2 {
        let first = positive_lits[0];
        if positive_lits.iter().any(|s| *s != first) {
            return true;
        }
    }
    if (has_atom_any || !positive_lits.is_empty())
        && line.negative.iter().any(|n| matches!(n, AtomKind::AtomAny))
    {
        return true;
    }
    if let Some(lit) = positive_lits.first()
        && line
            .negative
            .iter()
            .any(|n| matches!(n, AtomKind::AtomLit(s) if s.as_str() == *lit))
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
        && int_range_minus_negatives_is_empty(p_range, &neg_ranges)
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

fn int_range_minus_negatives_is_empty(p: IntRange, negatives: &[IntRange]) -> bool {
    let mut current: Vec<IntRange> = vec![p];
    for n in negatives {
        let mut next: Vec<IntRange> = Vec::new();
        for r in &current {
            next.extend(int_range_subtract(*r, *n));
        }
        current = next;
        if current.is_empty() {
            return true;
        }
    }
    current.is_empty()
}

fn int_range_subtract(a: IntRange, b: IntRange) -> Vec<IntRange> {
    let inter = match int_range_intersection(a, b) {
        Some(i) => i,
        None => return vec![a],
    };
    let mut out = Vec::new();
    if bound_lt(a.low, inter.low)
        && let Some(high) = bound_decrement(inter.low)
    {
        // `inter.low == Value(i128::MIN)` returns None: the slice
        // `[a.low, MIN - 1]` is mathematically empty, so we skip it.
        out.push(IntRange { low: a.low, high });
    }
    if bound_lt(inter.high, a.high)
        && let Some(low) = bound_increment(inter.high)
    {
        out.push(IntRange { low, high: a.high });
    }
    out
}

fn bound_decrement(a: IntBound) -> Option<IntBound> {
    use IntBound::*;
    match a {
        Value(x) => x.checked_sub(1).map(Value),
        NegInf => Some(NegInf),
        PosInf => Some(PosInf),
    }
}

fn bound_increment(a: IntBound) -> Option<IntBound> {
    use IntBound::*;
    match a {
        Value(x) => x.checked_add(1).map(Value),
        NegInf => Some(NegInf),
        PosInf => Some(PosInf),
    }
}

// ---------------------------------------------------------------------
// Float literal kind
// ---------------------------------------------------------------------

fn check_float_lit_kind(line: &Line) -> bool {
    let mut positive_floats: Vec<f64> = Vec::new();
    let mut has_float = false;
    for p in &line.positive {
        match p {
            AtomKind::FloatLit(f) => positive_floats.push(f.0),
            AtomKind::Float => has_float = true,
            _ => {}
        }
    }
    if positive_floats.len() >= 2 {
        let first = positive_floats[0];
        if positive_floats.iter().any(|f| *f != first) {
            return true;
        }
    }
    if (has_float || !positive_floats.is_empty())
        && line.negative.iter().any(|n| matches!(n, AtomKind::Float))
    {
        return true;
    }
    if let Some(lit) = positive_floats.first()
        && line
            .negative
            .iter()
            .any(|n| matches!(n, AtomKind::FloatLit(f) if f.0 == *lit))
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
        for n in &line.negative {
            if let AtomKind::Tuple(neg_elems) = n
                && neg_elems.len() == arity
                && merged.iter().zip(neg_elems.iter()).all(|(p, ne)| {
                    is_subtype_with_assumptions(ctx, *p, *ne, assumptions, current_module)
                })
            {
                return true;
            }
            if matches!(n, AtomKind::TupleAny) {
                return true;
            }
        }
    }

    if has_tuple_any
        && line
            .negative
            .iter()
            .any(|n| matches!(n, AtomKind::TupleAny))
    {
        return true;
    }
    false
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
    // case, but a range that is semantically top yet interned as a
    // distinct `Type` -- e.g. `¬empty_tuple`, which BDD-reduces to `any`
    // but is not the same arena index -- slips past that identity check.
    // Recognise top semantically here so `FunctionAnyArity(¬empty)`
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

    // Per-arity sweep on the concrete-arrow buckets. Returns immediately
    // with "non-empty" the moment any bucket admits a witness. If every
    // bucket empties, fall through to the FunctionAny / FunctionAnyArity
    // residue check.
    let mut all_buckets_empty = true;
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
            all_buckets_empty = false;
            // Continue checking other buckets so the loop body's borrow
            // pattern stays simple; the final return uses this flag.
        }
    }
    if !all_buckets_empty {
        return false;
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

    if has_function_any_pos {
        // pos has FunctionAny: value is some function, ANY arity. Without
        // has_function_any_neg (already handled), the neg cannot cover an
        // unbounded family of arities. The pos_range_ceiling (from any
        // FunctionAnyArity also in pos) further narrows the value's
        // range. The value exists at arities NOT in neg_by_arity, where
        // only neg_any_arity_ranges can constrain it.
        //
        // At those "free" arities, the value is in (pos_range_ceiling)
        // minus (⋃ neg_any_arity_ranges constrained values).
        //
        // For a witness to exist: pos_range_ceiling minus (⋃ neg ranges) is
        // non-empty.
        if neg_any_arity_ranges.is_empty() {
            return false;
        }
        let mut neg_r_union = ctx.none();
        for r in &neg_any_arity_ranges {
            neg_r_union = crate::bdd::apply::bdd_or(ctx, neg_r_union, *r);
        }
        let diff = bdd_diff(ctx, pos_range_ceiling, neg_r_union);
        if !is_empty_with_assumptions(ctx, diff, assumptions, current_module) {
            return false;
        }
        return true;
    }

    if !pos_any_arity_ranges.is_empty() {
        // pos has only FunctionAnyArity, no FunctionAny, no concrete arrows.
        // The value is some-arity function with range in pos_range_ceiling.
        // Empty iff every such function is covered by neg. Negs cover via:
        //   - neg_any_arity_ranges: covers values whose range is in any of
        //     them, at every arity.
        //   - neg concrete: covers a specific arity bucket only.
        //
        // For a witness to exist, we need an arity NOT in neg_by_arity
        // where pos_range_ceiling minus (⋃ neg_any_arity_ranges) is non-empty.
        // Since arities are unbounded (always some k not in neg_by_arity),
        // the question reduces to: pos_range_ceiling minus (⋃ neg ranges)
        // is non-empty?
        let mut neg_r_union = ctx.none();
        for r in &neg_any_arity_ranges {
            neg_r_union = crate::bdd::apply::bdd_or(ctx, neg_r_union, *r);
        }
        let diff = bdd_diff(ctx, pos_range_ceiling, neg_r_union);
        if !is_empty_with_assumptions(ctx, diff, assumptions, current_module) {
            return false;
        }
        return true;
    }

    // No positive function constraints. Negative-only lines decide
    // emptiness via the outer cross-kind shape; defer.
    false
}

/// `a \ b`: difference via `a ∩ ¬b`. Helper for the FunctionAnyArity
/// range checks where we ask "is some part of a outside b?".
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
    if live.is_empty() {
        return false;
    }

    let live_n = live.len();
    // The canonical rule is exponential in the number of live positive
    // arrows. Beyond this cap, preserve soundness by giving up precision
    // instead of beginning an impractical search.
    const FRISCH_LIVE_N_CAP: usize = 24;
    if live_n > FRISCH_LIVE_N_CAP {
        return false;
    }

    let arity = pos[live[0]].0.len();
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
    if positive_subsets_empty(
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
        return true;
    }

    // Phase 2: canonical Lemma A.1 witness search.
    let domain_union_full = input_tuples.iter().fold(none, |acc, input| {
        crate::bdd::apply::bdd_or(ctx, acc, *input)
    });
    let neg_inputs: Vec<Type> = neg
        .iter()
        .map(|(domain, _)| encode_input(ctx, domain))
        .collect();
    let mut possible_witnesses: Vec<bool> = neg_inputs
        .iter()
        .map(|input| {
            is_subtype_with_assumptions(ctx, *input, domain_union_full, assumptions, current_module)
        })
        .collect();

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
    }
    possible_witnesses.into_iter().any(|possible| possible)
}

/// Visit each non-empty positive-arrow subset once.
///
/// `domain_scratch[depth]` is the component-wise domain intersection for the
/// currently selected subset. If adding an arrow makes that domain empty, all
/// supersets on that branch are also empty and can be skipped.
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
) -> bool {
    for live_index in start..live.len() {
        let (domain, arrow_range) = &pos[live[live_index]];
        let domain_empty = {
            let (completed, remaining) = domain_scratch.split_at_mut(depth + 1);
            let current = &completed[depth];
            let next = &mut remaining[0];
            for (output, (left, right)) in next.iter_mut().zip(current.iter().zip(domain.iter())) {
                *output = bdd_and(ctx, *left, *right);
            }
            next.iter().any(|component| {
                is_empty_with_assumptions(ctx, *component, assumptions, current_module)
            })
        };
        if domain_empty {
            continue;
        }

        let next_range = bdd_and(ctx, range, *arrow_range);
        if is_empty_with_assumptions(ctx, next_range, assumptions, current_module) {
            return true;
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
        if covered_by_negative
            || positive_subsets_empty(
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
            )
        {
            return true;
        }
    }
    false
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

    // Current arrow belongs to P \\ I'.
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

// ---------------------------------------------------------------------
// Map kind
// ---------------------------------------------------------------------

fn check_map_kind(
    ctx: &TypeCtx,
    line: &Line,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> bool {
    let mut positive_maps: Vec<&MapShape> = Vec::new();
    for p in &line.positive {
        if let AtomKind::Map(s) = p {
            positive_maps.push(s);
        }
    }
    if positive_maps.is_empty() {
        return false;
    }
    let merged = match merge_map_shapes(ctx, &positive_maps, assumptions, current_module) {
        Some(m) => m,
        None => return true,
    };

    for n in &line.negative {
        if let AtomKind::Map(neg_shape) = n
            && map_shape_subsumed_by(&merged, neg_shape)
        {
            return true;
        }
    }
    false
}

/// Conservative map-shape subsumption: `true` when every value admitted by
/// `pos` is provably admitted by `neg`. The current rule is identity
/// (same required / optional / rest shapes), a sound under-approximation:
/// it never reports a non-empty line empty. A future finer map-subtype
/// decision (non-identical required / optional / rest shapes) would need
/// the ctx and the in-flight assumptions; the call site passes both today,
/// so widening this signature back is a local change.
fn map_shape_subsumed_by(pos: &MapShape, neg: &MapShape) -> bool {
    pos == neg
}

fn merge_map_shapes(
    ctx: &TypeCtx,
    maps: &[&MapShape],
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
) -> Option<MapShape> {
    let mut acc = (*maps[0]).clone();
    let mut scratch = MapMergeScratch::default();
    for m in &maps[1..] {
        acc = merge_two_maps(ctx, &acc, m, assumptions, current_module, &mut scratch)?;
    }
    Some(acc)
}

#[derive(Default)]
struct MapMergeScratch {
    a_index: HashMap<Type, Type>,
    a_order: Vec<Type>,
    b_index: HashMap<Type, Type>,
    b_only_emitted: HashMap<Type, ()>,
    optional_keys: HashMap<Type, ()>,
    b_optional_index: HashMap<Type, Type>,
}

impl MapMergeScratch {
    fn prepare(&mut self, a: &MapShape, b: &MapShape) {
        self.a_index.clear();
        self.a_order.clear();
        self.b_index.clear();
        self.b_only_emitted.clear();
        self.optional_keys.clear();
        self.b_optional_index.clear();

        self.a_index.reserve(a.required.len());
        self.a_order.reserve(a.required.len());
        self.b_index.reserve(b.required.len());
        self.b_only_emitted.reserve(b.required.len());
        self.optional_keys.reserve(a.optional.len());
        self.b_optional_index.reserve(b.optional.len());
    }
}

fn merge_two_maps(
    ctx: &TypeCtx,
    a: &MapShape,
    b: &MapShape,
    assumptions: &HashMap<Type, bool>,
    current_module: Option<&ModuleRef>,
    scratch: &mut MapMergeScratch,
) -> Option<MapShape> {
    use std::collections::hash_map::Entry;

    scratch.prepare(a, b);

    // Required entries: every key in either side stays required; overlapping
    // keys intersect their value types.
    for (k, v) in &a.required {
        match scratch.a_index.entry(*k) {
            Entry::Occupied(mut entry) => {
                let merged = bdd_and(ctx, *entry.get(), *v);
                entry.insert(merged);
            }
            Entry::Vacant(entry) => {
                entry.insert(*v);
                scratch.a_order.push(*k);
            }
        }
    }
    for (k, v) in &b.required {
        scratch
            .b_index
            .entry(*k)
            .and_modify(|existing| *existing = bdd_and(ctx, *existing, *v))
            .or_insert(*v);
    }

    let mut required: Vec<(Type, Type)> = Vec::with_capacity(scratch.a_order.len());
    for k in &scratch.a_order {
        let v = scratch.a_index[k];
        let merged_v = match scratch.b_index.get(k) {
            Some(bv) => bdd_and(ctx, v, *bv),
            None => v,
        };
        if is_empty_with_assumptions(ctx, merged_v, assumptions, current_module) {
            return None;
        }
        required.push((*k, merged_v));
    }
    for (k, _) in &b.required {
        if scratch.a_index.contains_key(k) || scratch.b_only_emitted.contains_key(k) {
            continue;
        }
        let merged_v = scratch.b_index[k];
        if is_empty_with_assumptions(ctx, merged_v, assumptions, current_module) {
            return None;
        }
        scratch.b_only_emitted.insert(*k, ());
        required.push((*k, merged_v));
    }

    // Optional entries: union both sides, intersecting values on
    // overlapping keys.
    let mut optional: Vec<(Type, Type)> = Vec::with_capacity(a.optional.len() + b.optional.len());
    for (k, v) in &b.optional {
        scratch
            .b_optional_index
            .entry(*k)
            .and_modify(|existing| *existing = bdd_and(ctx, *existing, *v))
            .or_insert(*v);
    }
    for (k, v) in &a.optional {
        scratch.optional_keys.insert(*k, ());
        let merged_v = match scratch.b_optional_index.get(k) {
            Some(bv) => bdd_and(ctx, *v, *bv),
            None => *v,
        };
        optional.push((*k, merged_v));
    }
    for (k, v) in &b.optional {
        if !scratch.optional_keys.contains_key(k) {
            optional.push((*k, *v));
        }
    }

    // Rest entry: intersect both sides when both present.
    let rest = match (a.rest, b.rest) {
        (None, None) => None,
        (Some(r), None) | (None, Some(r)) => Some(r),
        (Some((ka, va)), Some((kb, vb))) => {
            let merged_k = bdd_and(ctx, ka, kb);
            let merged_v = bdd_and(ctx, va, vb);
            Some((merged_k, merged_v))
        }
    };

    Some(MapShape {
        required,
        optional,
        rest,
    })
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
/// type `mu X. T | Cons(H, X)` (OTP's `?nonempty_list(H, T)`): a
/// non-empty spine of `H` elements terminated by a value drawn from `T`.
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

fn check_bitstring_kind(line: &Line) -> bool {
    let mut bits: Vec<(u32, u32)> = Vec::new();
    for p in &line.positive {
        if let AtomKind::Bitstring { unit, base } = p {
            bits.push((*unit, *base));
        }
    }
    if bits.len() >= 2 {
        let mut acc = bits[0];
        for (u, b) in &bits[1..] {
            match bitstring_intersection(acc.0, acc.1, *u, *b) {
                BitstringInter::NonEmpty(uu, bb) => acc = (uu, bb),
                BitstringInter::Empty => return true,
                // LCM overflowed u32: intersection is non-empty (the GCD
                // base-alignment check passed) but we cannot represent it
                // as a (u32, u32) progression. Be conservative: do not
                // claim emptiness here, and skip the negative-subset
                // check (which needs a concrete acc to be sound).
                BitstringInter::Unknown => return false,
            }
        }
        for n in &line.negative {
            if let AtomKind::Bitstring { unit: nu, base: nb } = n
                && bitstring_subset(acc.0, acc.1, *nu, *nb)
            {
                return true;
            }
        }
    }
    false
}

/// Result of intersecting two bitstring progressions.
///
/// `Unknown` means the intersection is non-empty but the resulting LCM
/// exceeds `u32::MAX`, so the (unit, base) representation cannot hold
/// it. Callers must treat `Unknown` as "not provably empty" (the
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
/// when the intersection is non-empty but `lcm` exceeds `u32::MAX` so the
/// witness cannot be represented. The lattice's emptiness checks must
/// treat `Unknown` as "not provably empty"; collapsing it to `Empty` is
/// unsound (the integer-valued intersection still exists beyond u32
/// range).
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
    if user.len() >= 2 {
        let (first_ref, first_args) = user[0];
        if user
            .iter()
            .any(|(r, args)| *r != first_ref || args.len() != first_args.len())
        {
            return true;
        }
        let arity = first_args.len();
        let mut merged: Vec<Type> = (0..arity).map(|_| ctx.any()).collect();
        for (_, args) in &user {
            for (i, t) in args.iter().enumerate() {
                merged[i] = bdd_and(ctx, merged[i], *t);
            }
        }
        if merged
            .iter()
            .any(|c| is_empty_with_assumptions(ctx, *c, assumptions, current_module))
        {
            return true;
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
        return None;
    }
    // `expand_depth` cap on recursive body unfolding; `None` keeps the
    // line alive structurally (conservative).
    let _expand_guard = crate::widening::ExpandDepthGuard::enter(ctx)?;
    let mut acc = ctx.any();
    let mut user_atom_types: Vec<Type> = Vec::new();
    for (r, args) in user {
        let body = ctx.resolve_user_type(r, args.len())?;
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

fn top_kind(a: &AtomKind) -> Option<TopKind> {
    use AtomKind as A;
    Some(match a {
        A::AtomLit(_) | A::AtomAny => TopKind::Atom,
        A::IntRange(_) => TopKind::Int,
        A::Float | A::FloatLit(_) => TopKind::Float,
        A::Bitstring { .. } => TopKind::Bitstring,
        A::Tuple(_) | A::TupleAny => TopKind::Tuple,
        A::EmptyList | A::Cons(_, _) | A::ProperList(_) => TopKind::List,
        // ImproperList(H, T) is NOT a pure list-kind atom: its termination
        // value-set `T` (the bare spine terminator) can be of any kind, so
        // it must not participate in cross-kind disjointness. Excluded
        // from the partition (like UserType / Opaque) so the leaf decides
        // its relationships via the unfold in `check_list_kind`.
        A::ImproperList(_) => return None,
        A::Map(_) => TopKind::Map,
        A::Function(_, _) | A::FunctionAny | A::FunctionAnyArity(_) => TopKind::Function,
        A::Pid => TopKind::Pid,
        A::Port => TopKind::Port,
        A::Reference => TopKind::Reference,
        A::Param(_) => TopKind::Param,
        A::UserType(_, _) => TopKind::User,
        A::Opaque(_, _) => TopKind::Opaque,
    })
}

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

fn int_range_contains(outer: IntRange, inner: IntRange) -> bool {
    bound_le(outer.low, inner.low) && bound_le(inner.high, outer.high)
}

fn max_bound(a: IntBound, b: IntBound) -> IntBound {
    use IntBound::*;
    match (a, b) {
        (PosInf, _) | (_, PosInf) => PosInf,
        (NegInf, x) | (x, NegInf) => x,
        (Value(x), Value(y)) => Value(x.max(y)),
    }
}

fn min_bound(a: IntBound, b: IntBound) -> IntBound {
    use IntBound::*;
    match (a, b) {
        (NegInf, _) | (_, NegInf) => NegInf,
        (PosInf, x) | (x, PosInf) => x,
        (Value(x), Value(y)) => Value(x.min(y)),
    }
}

fn bound_le(a: IntBound, b: IntBound) -> bool {
    use IntBound::*;
    match (a, b) {
        (NegInf, _) => true,
        (_, PosInf) => true,
        (PosInf, _) | (_, NegInf) => false,
        (Value(x), Value(y)) => x <= y,
    }
}

fn bound_lt(a: IntBound, b: IntBound) -> bool {
    use IntBound::*;
    match (a, b) {
        (NegInf, NegInf) => false,
        (NegInf, _) => true,
        (PosInf, _) | (_, NegInf) => false,
        (_, PosInf) => true,
        (Value(x), Value(y)) => x < y,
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
                owned_args.len() as u8,
            );
            let opaque_ref = TypeRef::new(
                ModuleRef::erlang("shared_args"),
                "opaque".parse().unwrap(),
                owned_args.len() as u8,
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
    fn int_range_subtract_no_panic_on_extreme_bounds() {
        let any = IntRange {
            low: IntBound::NegInf,
            high: IntBound::PosInf,
        };
        let extreme_low = IntRange {
            low: IntBound::Value(i128::MIN),
            high: IntBound::Value(0),
        };
        let extreme_high = IntRange {
            low: IntBound::Value(0),
            high: IntBound::Value(i128::MAX),
        };
        let lo = int_range_subtract(any, extreme_low);
        assert!(lo.iter().all(|r| r.low != IntBound::PosInf));
        let hi = int_range_subtract(any, extreme_high);
        assert!(hi.iter().all(|r| r.high != IntBound::NegInf));
    }

    #[test]
    fn bound_decrement_increment_saturate_on_overflow() {
        assert_eq!(bound_decrement(IntBound::Value(i128::MIN)), None);
        assert_eq!(bound_increment(IntBound::Value(i128::MAX)), None);
        assert_eq!(bound_decrement(IntBound::NegInf), Some(IntBound::NegInf));
        assert_eq!(bound_increment(IntBound::PosInf), Some(IntBound::PosInf));
        assert_eq!(
            bound_decrement(IntBound::Value(0)),
            Some(IntBound::Value(-1))
        );
        assert_eq!(
            bound_increment(IntBound::Value(0)),
            Some(IntBound::Value(1))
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
    fn frisch_arrows_at_cap_do_not_materialise_the_subset_table() {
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
        // search prunes after the singleton subsets. The table implementation
        // allocated 2 * 2^24 Type entries before observing that fact.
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
        if live.is_empty() {
            return false;
        }
        if live.len() > 24 {
            return false;
        }

        let upper = 1usize << live.len();
        let arity = pos[live[0]].0.len();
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
    fn frisch_multi_neg_split_domain_joint_coverage_is_empty() {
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
    fn frisch_multi_neg_positive_excess_range_is_non_empty() {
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
    fn frisch_multi_neg_uncovered_negative_is_non_empty() {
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
    fn frisch_multi_neg_empty_domain_negative_is_empty() {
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

    type RawMapShape = (
        Vec<(usize, usize)>,
        Vec<(usize, usize)>,
        Option<(usize, usize)>,
    );

    fn materialize_map_shape(raw: RawMapShape, keys: &[Type], values: &[Type]) -> MapShape {
        let (required, optional, rest) = raw;
        let entries = |pairs: Vec<(usize, usize)>| {
            pairs
                .into_iter()
                .map(|(key, value)| (keys[key], values[value]))
                .collect()
        };
        MapShape {
            required: entries(required),
            optional: entries(optional),
            rest: rest.map(|(key, value)| (keys[key], values[value])),
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn reused_map_merge_scratch_matches_fresh_reference(
            raw_a in (
                prop::collection::vec((0usize..4, 0usize..5), 0..8),
                prop::collection::vec((0usize..4, 0usize..5), 0..8),
                prop::option::of((0usize..4, 0usize..5)),
            ),
            raw_b in (
                prop::collection::vec((0usize..4, 0usize..5), 0..8),
                prop::collection::vec((0usize..4, 0usize..5), 0..8),
                prop::option::of((0usize..4, 0usize..5)),
            ),
            raw_c in (
                prop::collection::vec((0usize..4, 0usize..5), 0..8),
                prop::collection::vec((0usize..4, 0usize..5), 0..8),
                prop::option::of((0usize..4, 0usize..5)),
            ),
        ) {
            let ctx = TypeCtx::new();
            let keys = [
                ctx.atom_lit("a".parse().unwrap()),
                ctx.atom_lit("b".parse().unwrap()),
                ctx.atom_lit("c".parse().unwrap()),
                ctx.atom_any(),
            ];
            let values = [
                ctx.none(),
                ctx.integer(),
                ctx.atom_any(),
                ctx.boolean(),
                ctx.any(),
            ];
            let a = materialize_map_shape(raw_a, &keys, &values);
            let b = materialize_map_shape(raw_b, &keys, &values);
            let c = materialize_map_shape(raw_c, &keys, &values);
            let assumptions = HashMap::new();
            let mut scratch = MapMergeScratch::default();

            let expected_ab =
                merge_two_maps_fresh_reference(&ctx, &a, &b, &assumptions, None);
            let actual_ab =
                merge_two_maps(&ctx, &a, &b, &assumptions, None, &mut scratch);
            prop_assert_eq!(actual_ab, expected_ab);

            // Reuse the populated scratch immediately with a different pair:
            // duplicate keys, ordering tables, and optional indexes from the
            // first merge must not leak into the second.
            let expected_bc =
                merge_two_maps_fresh_reference(&ctx, &b, &c, &assumptions, None);
            let actual_bc =
                merge_two_maps(&ctx, &b, &c, &assumptions, None, &mut scratch);
            prop_assert_eq!(actual_bc, expected_bc);
        }
    }

    #[test]
    fn map_merge_scratch_clear_retains_capacity_and_zeroes_state() {
        let ctx = TypeCtx::new();
        let int = ctx.integer();
        let a_required = (0..64)
            .map(|index| {
                (
                    ctx.atom_lit(format!("a_required_{index}").parse().unwrap()),
                    int,
                )
            })
            .collect();
        let b_required = (0..64)
            .map(|index| {
                (
                    ctx.atom_lit(format!("b_required_{index}").parse().unwrap()),
                    int,
                )
            })
            .collect();
        let a_optional: Vec<(Type, Type)> = (0..64)
            .map(|index| {
                (
                    ctx.atom_lit(format!("optional_{index}").parse().unwrap()),
                    int,
                )
            })
            .collect();
        let b_optional = a_optional.clone();
        let large_a = MapShape {
            required: a_required,
            optional: a_optional,
            rest: Some((ctx.atom_any(), int)),
        };
        let large_b = MapShape {
            required: b_required,
            optional: b_optional,
            rest: Some((ctx.atom_any(), int)),
        };
        let mut scratch = MapMergeScratch::default();
        let merged = merge_two_maps(
            &ctx,
            &large_a,
            &large_b,
            &HashMap::new(),
            None,
            &mut scratch,
        );
        assert!(merged.is_some());
        assert!(!scratch.a_index.is_empty());
        assert!(!scratch.a_order.is_empty());
        assert!(!scratch.b_index.is_empty());
        assert!(!scratch.b_only_emitted.is_empty());
        assert!(!scratch.optional_keys.is_empty());
        assert!(!scratch.b_optional_index.is_empty());

        let capacities = (
            scratch.a_index.capacity(),
            scratch.a_order.capacity(),
            scratch.b_index.capacity(),
            scratch.b_only_emitted.capacity(),
            scratch.optional_keys.capacity(),
            scratch.b_optional_index.capacity(),
        );
        let empty = MapShape {
            required: vec![],
            optional: vec![],
            rest: None,
        };
        scratch.prepare(&empty, &empty);

        assert!(scratch.a_index.is_empty());
        assert!(scratch.a_order.is_empty());
        assert!(scratch.b_index.is_empty());
        assert!(scratch.b_only_emitted.is_empty());
        assert!(scratch.optional_keys.is_empty());
        assert!(scratch.b_optional_index.is_empty());
        assert_eq!(
            capacities,
            (
                scratch.a_index.capacity(),
                scratch.a_order.capacity(),
                scratch.b_index.capacity(),
                scratch.b_only_emitted.capacity(),
                scratch.optional_keys.capacity(),
                scratch.b_optional_index.capacity(),
            )
        );
    }

    /// The former per-call allocation lifecycle, retained as an exact
    /// small-input oracle for scratch reuse.
    fn merge_two_maps_fresh_reference(
        ctx: &TypeCtx,
        a: &MapShape,
        b: &MapShape,
        assumptions: &HashMap<Type, bool>,
        current_module: Option<&ModuleRef>,
    ) -> Option<MapShape> {
        use std::collections::hash_map::Entry;

        let mut a_index: HashMap<Type, Type> = HashMap::with_capacity(a.required.len());
        let mut a_order: Vec<Type> = Vec::with_capacity(a.required.len());
        for (k, v) in &a.required {
            match a_index.entry(*k) {
                Entry::Occupied(mut entry) => {
                    let merged = bdd_and(ctx, *entry.get(), *v);
                    entry.insert(merged);
                }
                Entry::Vacant(entry) => {
                    entry.insert(*v);
                    a_order.push(*k);
                }
            }
        }
        let mut b_index: HashMap<Type, Type> = HashMap::with_capacity(b.required.len());
        for (k, v) in &b.required {
            b_index
                .entry(*k)
                .and_modify(|existing| *existing = bdd_and(ctx, *existing, *v))
                .or_insert(*v);
        }

        let mut required: Vec<(Type, Type)> = Vec::with_capacity(a_order.len());
        for k in &a_order {
            let v = a_index[k];
            let merged_v = match b_index.get(k) {
                Some(bv) => bdd_and(ctx, v, *bv),
                None => v,
            };
            if is_empty_with_assumptions(ctx, merged_v, assumptions, current_module) {
                return None;
            }
            required.push((*k, merged_v));
        }
        let mut b_only_emitted: HashMap<Type, ()> = HashMap::with_capacity(b_index.len());
        for (k, _) in &b.required {
            if a_index.contains_key(k) || b_only_emitted.contains_key(k) {
                continue;
            }
            let merged_v = b_index[k];
            if is_empty_with_assumptions(ctx, merged_v, assumptions, current_module) {
                return None;
            }
            b_only_emitted.insert(*k, ());
            required.push((*k, merged_v));
        }

        let mut optional: Vec<(Type, Type)> =
            Vec::with_capacity(a.optional.len() + b.optional.len());
        let mut opt_keys: HashMap<Type, ()> = HashMap::with_capacity(a.optional.len());
        let mut b_opt_index: HashMap<Type, Type> = HashMap::with_capacity(b.optional.len());
        for (k, v) in &b.optional {
            b_opt_index
                .entry(*k)
                .and_modify(|existing| *existing = bdd_and(ctx, *existing, *v))
                .or_insert(*v);
        }
        for (k, v) in &a.optional {
            opt_keys.insert(*k, ());
            let merged_v = match b_opt_index.get(k) {
                Some(bv) => bdd_and(ctx, *v, *bv),
                None => *v,
            };
            optional.push((*k, merged_v));
        }
        for (k, v) in &b.optional {
            if !opt_keys.contains_key(k) {
                optional.push((*k, *v));
            }
        }

        let rest = match (a.rest, b.rest) {
            (None, None) => None,
            (Some(r), None) | (None, Some(r)) => Some(r),
            (Some((ka, va)), Some((kb, vb))) => Some((bdd_and(ctx, ka, kb), bdd_and(ctx, va, vb))),
        };

        Some(MapShape {
            required,
            optional,
            rest,
        })
    }

    #[test]
    fn merge_two_maps_preserves_b_optional_and_rest() {
        let ctx = TypeCtx::new();
        let int = ctx.integer();
        let atom = ctx.atom_any();
        let key_a = ctx.atom_lit("a".parse().unwrap());
        let key_b = ctx.atom_lit("b".parse().unwrap());
        let key_rest = ctx.atom_any();
        let a_shape = MapShape {
            required: vec![],
            optional: vec![(key_a, int)],
            rest: Some((key_rest, int)),
        };
        let b_shape = MapShape {
            required: vec![],
            optional: vec![(key_b, atom)],
            rest: Some((key_rest, atom)),
        };
        let merged = merge_two_maps(
            &ctx,
            &a_shape,
            &b_shape,
            &HashMap::new(),
            None,
            &mut MapMergeScratch::default(),
        )
        .expect("required-empty maps merge cleanly");
        assert!(merged.optional.iter().any(|(k, _)| *k == key_a));
        assert!(merged.optional.iter().any(|(k, _)| *k == key_b));
        let (_, rv) = merged.rest.expect("rest must survive merge");
        assert!(crate::ops::is_empty(&ctx, rv));
    }
}
