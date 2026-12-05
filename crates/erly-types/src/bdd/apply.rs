//! Apply operations on BDDs: union (`bdd_or`), intersection (`bdd_and`),
//! complement (`bdd_not`).
//!
//! Standard Bryant-style recursive walk with hash-cons memoisation
//! through the ctx unique-table. `mk_branch` performs four reductions:
//!
//! 1. Bryant reduction: when both children are the same node, return that
//!    child directly.
//! 2. Simplify-under-constraint: walk `if_in` and replace any inner
//!    branch whose atom is implied true or false by the outer atom with
//!    the appropriate child. Symmetrically walk `if_out` under the negated
//!    outer atom. This is what makes operationally-equal types intern to
//!    the same index.
//! 3. Redundant-positive-atom elimination: when `if_out == False`, the
//!    branch encodes `atom AND if_in`. If every positive atom in `if_in`
//!    already implies `atom` (i.e. `if_in ⊆ atom`), `atom` adds no
//!    constraint and the branch reduces to `if_in` directly. Example:
//!    `Branch{IntRange::all, Branch{IntRange{1,10}, True, False}, False}`
//!    → `Branch{IntRange{1,10}, True, False}`. This canonicalises
//!    `(integer()|float()) & 1..10` to `1..10` rather than leaving it as a
//!    two-level Intersection node.
//! 4. Redundant-negative-atom elimination: the symmetric dual of (3). When
//!    `if_in == False`, the branch encodes `~atom AND if_out`. If every
//!    positive atom in `if_out` is disjoint from `atom` (i.e.
//!    `if_out ⊆ ~atom`), `~atom` adds no constraint and the branch reduces
//!    to `if_out`. Example: `Branch{AtomAny, False, integer()}` → `integer()`
//!    (integer() values are never atoms, so `~atom()` is vacuous).
//!
//! When two single-positive-atom branches of the same kind meet inside
//! `bdd_and`, per-kind merging fuses them into a single merged atom rather
//! than building a two-level branch, keeping the BDD shallow.
//!
//! The per-call apply table avoids exponential re-visits of shared
//! sub-DAG vertices within one recursive walk. The same walk also owns
//! one restriction scratch table: `mk_branch` clears it between distinct
//! outer-atom constraints but retains its allocation across branch
//! reductions. Cross-call memoisation is the ctx computed-table, applied
//! at the `ops` entry points.

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::bdd::TopKind;
use crate::bdd::node::BddNode;
use crate::bdd::order::cmp_atom;
use crate::ctx::{Type, TypeCtx};
use crate::kind::{
    AtomKind, IntRange, bound_le, int_range_contains, int_range_disjoint, max_bound, min_bound,
};

type ApplyCacheBin = HashMap<(Type, Type), Type>;
type ApplyCacheUn = HashMap<Type, Type>;

#[derive(Default)]
struct BranchReducer {
    restrict_cache: ApplyCacheUn,
}

impl BranchReducer {
    fn mk_branch(&mut self, ctx: &TypeCtx, atom: AtomKind, if_in: Type, if_out: Type) -> Type {
        self.restrict_cache.clear();
        let simplified_in = restrict_under_atom(ctx, if_in, &atom, true, &mut self.restrict_cache);
        self.restrict_cache.clear();
        let simplified_out =
            restrict_under_atom(ctx, if_out, &atom, false, &mut self.restrict_cache);
        finish_branch(ctx, atom, simplified_in, simplified_out)
    }
}

/// Build (or look up) a BDD branch with reduction and simplification.
pub fn mk_branch(ctx: &TypeCtx, atom: AtomKind, if_in: Type, if_out: Type) -> Type {
    BranchReducer::default().mk_branch(ctx, atom, if_in, if_out)
}

fn finish_branch(ctx: &TypeCtx, atom: AtomKind, if_in: Type, if_out: Type) -> Type {
    // Reduction 1: Bryant -- both children equal, no decision needed.
    if if_in == if_out {
        return if_in;
    }
    // Reduction 3: `if_out == False` => branch encodes `atom AND if_in`.
    // When every positive-chain atom in `if_in` already implies `atom`,
    // the outer atom adds no constraint: return `if_in` directly.
    if ctx.is_false(if_out) && positive_chain_implies_atom(ctx, if_in, &atom) {
        return if_in;
    }
    // Reduction 4: `if_in == False` => branch encodes `~atom AND if_out`.
    // When every positive-chain atom in `if_out` is disjoint from `atom`,
    // the `~atom` guard is vacuous: return `if_out` directly.
    if ctx.is_false(if_in) && positive_chain_disjoint_from_atom(ctx, if_out, &atom) {
        return if_out;
    }
    // A child may acquire an earlier decision through a compound merge or
    // substitution. Lift that decision and take both children under it.
    if let Some(earlier) = [if_in, if_out]
        .into_iter()
        .filter_map(|child| {
            ctx.with_node(child, |node| match node {
                BddNode::Branch {
                    atom: child_atom, ..
                } if cmp_atom(child_atom, &atom) == Ordering::Less => Some(child_atom.clone()),
                _ => None,
            })
        })
        .min_by(cmp_atom)
    {
        crate::widening::bump_node_count(ctx);
        let split = |child| {
            ctx.with_node(child, |node| match node {
                BddNode::Branch {
                    atom,
                    if_in,
                    if_out,
                } if atoms_equal(atom, &earlier) => (*if_in, *if_out),
                _ => (child, child),
            })
        };
        let (yes_in, no_in) = split(if_in);
        let (yes_out, no_out) = split(if_out);
        let yes = mk_branch(ctx, atom.clone(), yes_in, yes_out);
        let no = mk_branch(ctx, atom, no_in, no_out);
        return mk_branch(ctx, earlier, yes, no);
    }
    ctx.intern(BddNode::Branch {
        atom,
        if_in,
        if_out,
    })
}

/// Returns `true` when `t` is a union-of-positive-atoms BDD (the
/// `Branch{A, True, rest}` chain shape) and every atom `A` in the chain
/// satisfies `atom_implies_pos(A, outer) == Some(true)`, i.e. every
/// value accepted by `t` is guaranteed to satisfy `outer`.
///
/// Conservative: returns `false` for any non-chain BDD shape (when
/// `if_in != True`), which keeps the outer atom in place rather than
/// risking an incorrect simplification.
fn positive_chain_implies_atom(ctx: &TypeCtx, t: Type, outer: &AtomKind) -> bool {
    match ctx.node(t) {
        BddNode::False => true, // empty set: vacuously contained in outer
        BddNode::True => false, // universe is not generally inside outer
        BddNode::Branch {
            atom,
            if_in,
            if_out,
        } => {
            if !ctx.is_true(if_in) {
                // Not a pure positive chain -- be conservative.
                return false;
            }
            // This atom contributes positively. It must imply outer.
            if atom_implies_pos(&atom, outer) != Some(true) {
                return false;
            }
            // The rest of the chain (if_out) must also be fully inside outer.
            positive_chain_implies_atom(ctx, if_out, outer)
        }
    }
}

/// Returns `true` when `t` is a union-of-positive-atoms BDD and every
/// atom `A` in the chain satisfies `atom_implies_pos(A, outer) ==
/// Some(false)`, i.e. every value accepted by `t` is guaranteed NOT to
/// satisfy `outer` (they are disjoint).
///
/// Conservative: returns `false` for non-chain BDD shapes.
fn positive_chain_disjoint_from_atom(ctx: &TypeCtx, t: Type, outer: &AtomKind) -> bool {
    match ctx.node(t) {
        BddNode::False => true, // empty set: vacuously disjoint from outer
        BddNode::True => false, // universe intersects outer (unless outer is empty, but we don't check that here)
        BddNode::Branch {
            atom,
            if_in,
            if_out,
        } => {
            if !ctx.is_true(if_in) {
                return false;
            }
            // This atom must be disjoint from outer.
            if atom_implies_pos(&atom, outer) != Some(false) {
                return false;
            }
            positive_chain_disjoint_from_atom(ctx, if_out, outer)
        }
    }
}

/// Walk `t` and replace any inner branches whose atom is implied
/// true / false by `(outer, polarity)`. `polarity == true` means the
/// outer is asserted; `polarity == false` means its negation.
fn restrict_under_atom(
    ctx: &TypeCtx,
    t: Type,
    outer: &AtomKind,
    polarity: bool,
    cache: &mut ApplyCacheUn,
) -> Type {
    if ctx.is_true(t) || ctx.is_false(t) {
        return t;
    }
    if let Some(&hit) = cache.get(&t) {
        return hit;
    }
    let result = match ctx.node(t) {
        BddNode::True => ctx.any(),
        BddNode::False => ctx.none(),
        BddNode::Branch {
            atom,
            if_in,
            if_out,
        } => match atom_implies(outer, polarity, &atom) {
            Some(true) => restrict_under_atom(ctx, if_in, outer, polarity, cache),
            Some(false) => restrict_under_atom(ctx, if_out, outer, polarity, cache),
            None => {
                let new_in = restrict_under_atom(ctx, if_in, outer, polarity, cache);
                let new_out = restrict_under_atom(ctx, if_out, outer, polarity, cache);
                if new_in == if_in && new_out == if_out {
                    t
                } else if new_in == new_out {
                    new_in
                } else {
                    ctx.intern(BddNode::Branch {
                        atom: atom.clone(),
                        if_in: new_in,
                        if_out: new_out,
                    })
                }
            }
        },
    };
    cache.insert(t, result);
    result
}

/// Decide whether an outer atom (with `polarity`) implies an inner atom
/// is true, false, or independent.
fn atom_implies(outer: &AtomKind, polarity: bool, inner: &AtomKind) -> Option<bool> {
    if polarity {
        atom_implies_pos(outer, inner)
    } else if atoms_equal(outer, inner) {
        // Asserting `~outer`: only outer == inner gives a definitive
        // answer (~outer asserts ~inner). Anything else is independent.
        Some(false)
    } else {
        None
    }
}

fn atom_implies_pos(outer: &AtomKind, inner: &AtomKind) -> Option<bool> {
    use AtomKind as A;
    if atoms_equal(outer, inner) {
        return Some(true);
    }
    match (outer, inner) {
        (A::AtomLit(_), A::AtomAny) => Some(true),
        (A::AtomAny, A::AtomLit(_)) => None,
        (A::AtomLit(x), A::AtomLit(y)) => Some(x == y),

        (A::IntRange(x), A::IntRange(y)) => {
            if int_range_contains(*y, *x) {
                Some(true)
            } else if int_range_disjoint(*x, *y) {
                Some(false)
            } else {
                None
            }
        }

        (A::FloatLit(_), A::Float) => Some(true),
        (A::Float, A::FloatLit(_)) => None,

        (A::Tuple(_), A::TupleAny) => Some(true),
        (A::TupleAny, A::Tuple(_)) => None,
        (A::Tuple(xs), A::Tuple(ys)) => {
            if xs.len() != ys.len() {
                Some(false)
            } else {
                None
            }
        }

        (A::Function(_, _), A::FunctionAny) => Some(true),
        (A::FunctionAny, A::Function(_, _)) => None,
        (A::Function(d1, _), A::Function(d2, _)) => {
            if d1.len() != d2.len() {
                Some(false)
            } else {
                None
            }
        }

        // FunctionAnyArity is the union over all arities of arrows with
        // that range. This `atom_implies_pos` decision returns:
        //   - `Some(true)`: outer is a subset of inner (subtype proven).
        //   - `Some(false)`: outer is DISJOINT from inner (subset of
        //     complement). Used by `positive_chain_disjoint_from_atom`
        //     for branch-reduction simplification. NOT "outer is not a
        //     subset"; that distinction is critical (Function([any], int)
        //     is not a subtype of FunctionAnyArity(other) in general, but
        //     the two are not disjoint either: whenever `int` and `other`
        //     overlap, an arity-1 arrow whose range lands in `int &
        //     other` inhabits both).
        //   - `None`: undecided; defer to the leaf algorithm.
        //
        // For all FunctionAnyArity cross-cases below: the function
        // family is one connected lattice (all functions are inhabitants
        // of FunctionAny), so members can never be DISJOINT. We never
        // return `Some(false)` here -- only `Some(true)` for proven
        // subtype, otherwise defer.
        (A::FunctionAnyArity(_), A::FunctionAny) => Some(true),
        (A::FunctionAny, A::FunctionAnyArity(_)) => None,
        (A::Function(_, _), A::FunctionAnyArity(_)) => None,
        (A::FunctionAnyArity(_), A::Function(_, _)) => None,
        (A::FunctionAnyArity(_), A::FunctionAnyArity(_)) => None,

        (A::EmptyList, A::ProperList(_)) => Some(true),
        (A::ProperList(_), A::EmptyList) => None,
        (A::EmptyList, A::Cons(_, _)) | (A::Cons(_, _), A::EmptyList) => Some(false),

        // Opaque and UserType bodies resolve to arbitrary kinds via the
        // body table, so eagerly collapsing `Opaque & Integer` (or
        // `UserType & Integer`) to `none` at construction time would
        // foreclose the D-OPAQUE-VIEW transparency rule and the body-table
        // substitution that the leaf machinery performs. Treat them as
        // independent here; the leaf decides cross-kind disjointness once
        // bodies are resolved.
        //
        // Same-kind distinct references (`UserType(A) vs UserType(B)`
        // with A != B; same for opaques) also stay `None` even though
        // "distinct names" looks like obvious disjointness: user-type
        // aliases can resolve to equal bodies (e.g. `file:date_time/0`
        // aliases `calendar:datetime/0`), and claiming disjointness
        // pre-resolution would foreclose body-table substitution. Both
        // same-kind and cross-kind UserType / Opaque combinations
        // therefore fall through to `None`; the leaf machinery is the
        // one place that resolves bodies and decides disjointness.
        (A::Opaque(_, _), _) | (_, A::Opaque(_, _)) => None,
        (A::UserType(_, _), _) | (_, A::UserType(_, _)) => None,

        // Cross-kind atoms with non-overlapping value domains.
        _ => {
            if cross_kind_disjoint(outer, inner) {
                Some(false)
            } else {
                None
            }
        }
    }
}

fn atoms_equal(a: &AtomKind, b: &AtomKind) -> bool {
    cmp_atom(a, b) == Ordering::Equal
}

fn cross_kind_disjoint(a: &AtomKind, b: &AtomKind) -> bool {
    let ka = atom_top_kind(a);
    let kb = atom_top_kind(b);
    matches!((ka, kb), (Some(k1), Some(k2)) if k1 != k2)
}

pub(crate) fn atom_top_kind(a: &AtomKind) -> Option<TopKind> {
    use AtomKind as A;
    Some(match a {
        A::AtomLit(_) | A::AtomAny => TopKind::Atom,
        A::IntRange(_) => TopKind::Int,
        A::Float | A::FloatLit(_) => TopKind::Float,
        A::Bitstring { .. } => TopKind::Bitstring,
        A::Tuple(_) | A::TupleAny => TopKind::Tuple,
        A::EmptyList | A::Cons(_, _) | A::ProperList(_) => TopKind::List,
        // ImproperList spans the list spine AND its termination value-set
        // (any kind), so it must never be declared cross-kind disjoint.
        // Returning `None` defers every ImproperList cross-case to the leaf
        // (mirrors UserType / Opaque).
        A::ImproperList(_) => return None,
        A::Map(_) => TopKind::Map,
        A::Function(_, _) | A::FunctionAny | A::FunctionAnyArity(_) => TopKind::Function,
        A::Pid => TopKind::Pid,
        A::Port => TopKind::Port,
        A::Reference => TopKind::Reference,
        A::Param(_) => return None,
        A::UserType(_, _) => TopKind::User,
        A::Opaque(_, _) => TopKind::Opaque,
    })
}

// ---------------------------------------------------------------------
// Bryant Apply
// ---------------------------------------------------------------------

/// Union of two BDDs. The bounded `expand_limit` over-approximation to
/// `any()` is applied by the caller in `ops::sup`.
pub fn bdd_or(ctx: &TypeCtx, a: Type, b: Type) -> Type {
    let mut cache: ApplyCacheBin = HashMap::new();
    let mut branch_reducer = BranchReducer::default();
    bdd_or_inner(ctx, a, b, &mut cache, &mut branch_reducer)
}

fn bdd_or_inner(
    ctx: &TypeCtx,
    a: Type,
    b: Type,
    cache: &mut ApplyCacheBin,
    branch_reducer: &mut BranchReducer,
) -> Type {
    if a == b {
        return a;
    }
    let key = order_pair(a, b);
    if let Some(&hit) = cache.get(&key) {
        return hit;
    }
    crate::widening::bump_node_count(ctx);
    if crate::widening::over_node_budget(ctx) {
        // Past the budget, stop expanding: return a placeholder without
        // touching the children or the arena. The enclosing op discards
        // the whole over-budget result, so the placeholder never escapes
        // and nothing past this point is cached.
        return ctx.any();
    }
    let na = ctx.node(a);
    let nb = ctx.node(b);
    let result = match (na, nb) {
        (BddNode::True, _) | (_, BddNode::True) => ctx.any(),
        (BddNode::False, _) => b,
        (_, BddNode::False) => a,
        (
            BddNode::Branch {
                atom: atom_a,
                if_in: in_a,
                if_out: out_a,
            },
            BddNode::Branch {
                atom: atom_b,
                if_in: in_b,
                if_out: out_b,
            },
        ) => match cmp_atom(&atom_a, &atom_b) {
            Ordering::Less => {
                let new_in = bdd_or_inner(ctx, in_a, b, cache, branch_reducer);
                let new_out = bdd_or_inner(ctx, out_a, b, cache, branch_reducer);
                branch_reducer.mk_branch(ctx, atom_a, new_in, new_out)
            }
            Ordering::Greater => {
                let new_in = bdd_or_inner(ctx, a, in_b, cache, branch_reducer);
                let new_out = bdd_or_inner(ctx, a, out_b, cache, branch_reducer);
                branch_reducer.mk_branch(ctx, atom_b, new_in, new_out)
            }
            Ordering::Equal => {
                let new_in = bdd_or_inner(ctx, in_a, in_b, cache, branch_reducer);
                let new_out = bdd_or_inner(ctx, out_a, out_b, cache, branch_reducer);
                branch_reducer.mk_branch(ctx, atom_a, new_in, new_out)
            }
        },
    };
    cache.insert(key, result);
    result
}

/// Intersection of two BDDs.
pub fn bdd_and(ctx: &TypeCtx, a: Type, b: Type) -> Type {
    let mut cache: ApplyCacheBin = HashMap::new();
    let mut branch_reducer = BranchReducer::default();
    bdd_and_inner(ctx, a, b, &mut cache, &mut branch_reducer)
}

fn bdd_and_inner(
    ctx: &TypeCtx,
    a: Type,
    b: Type,
    cache: &mut ApplyCacheBin,
    branch_reducer: &mut BranchReducer,
) -> Type {
    if a == b {
        return a;
    }
    let key = order_pair(a, b);
    if let Some(&hit) = cache.get(&key) {
        return hit;
    }
    crate::widening::bump_node_count(ctx);
    if crate::widening::over_node_budget(ctx) {
        // Past the budget, stop expanding: return a placeholder without
        // touching the children or the arena. The enclosing op discards
        // the whole over-budget result, so the placeholder never escapes
        // and nothing past this point is cached.
        return ctx.any();
    }
    let na = ctx.node(a);
    let nb = ctx.node(b);
    let result = match (na, nb) {
        (BddNode::False, _) | (_, BddNode::False) => ctx.none(),
        (BddNode::True, _) => b,
        (_, BddNode::True) => a,
        (
            BddNode::Branch {
                atom: atom_a,
                if_in: in_a,
                if_out: out_a,
            },
            BddNode::Branch {
                atom: atom_b,
                if_in: in_b,
                if_out: out_b,
            },
        ) => {
            // Per-kind merge: when both sides are bare positive
            // single-atom branches of the same top-level kind, fuse them
            // into a single merged atom, keeping the BDD shallow.
            if ctx.is_true(in_a)
                && ctx.is_false(out_a)
                && ctx.is_true(in_b)
                && ctx.is_false(out_b)
                && let Some(merged) =
                    merge_same_kind_atoms(ctx, &atom_a, &atom_b, cache, branch_reducer)
            {
                let merged = match merged {
                    AtomMerge::Left => a,
                    AtomMerge::Right => b,
                    AtomMerge::Resolved(merged) => merged,
                };
                cache.insert(key, merged);
                return merged;
            }
            match cmp_atom(&atom_a, &atom_b) {
                Ordering::Less => {
                    let new_in = bdd_and_inner(ctx, in_a, b, cache, branch_reducer);
                    let new_out = bdd_and_inner(ctx, out_a, b, cache, branch_reducer);
                    branch_reducer.mk_branch(ctx, atom_a, new_in, new_out)
                }
                Ordering::Greater => {
                    let new_in = bdd_and_inner(ctx, a, in_b, cache, branch_reducer);
                    let new_out = bdd_and_inner(ctx, a, out_b, cache, branch_reducer);
                    branch_reducer.mk_branch(ctx, atom_b, new_in, new_out)
                }
                Ordering::Equal => {
                    let new_in = bdd_and_inner(ctx, in_a, in_b, cache, branch_reducer);
                    let new_out = bdd_and_inner(ctx, out_a, out_b, cache, branch_reducer);
                    branch_reducer.mk_branch(ctx, atom_a, new_in, new_out)
                }
            }
        }
    };
    cache.insert(key, result);
    result
}

/// Complement of a BDD.
pub fn bdd_not(ctx: &TypeCtx, a: Type) -> Type {
    let mut cache: ApplyCacheUn = HashMap::new();
    let mut branch_reducer = BranchReducer::default();
    bdd_not_inner(ctx, a, &mut cache, &mut branch_reducer)
}

fn bdd_not_inner(
    ctx: &TypeCtx,
    a: Type,
    cache: &mut ApplyCacheUn,
    branch_reducer: &mut BranchReducer,
) -> Type {
    if let Some(&hit) = cache.get(&a) {
        return hit;
    }
    let result = match ctx.node(a) {
        BddNode::True => ctx.none(),
        BddNode::False => ctx.any(),
        BddNode::Branch {
            atom,
            if_in,
            if_out,
        } => {
            let new_in = bdd_not_inner(ctx, if_in, cache, branch_reducer);
            let new_out = bdd_not_inner(ctx, if_out, cache, branch_reducer);
            branch_reducer.mk_branch(ctx, atom, new_in, new_out)
        }
    };
    cache.insert(a, result);
    result
}

/// Stable ordering for an unordered pair of [`Type`]. `bdd_and` and
/// `bdd_or` are commutative, so `(a, b)` and `(b, a)` hit the same cache
/// slot when ordered consistently. Arena indices are stable within a ctx
/// and total, so they make a fine sort key.
fn order_pair(a: Type, b: Type) -> (Type, Type) {
    if a <= b { (a, b) } else { (b, a) }
}

/// A same-kind intersection result relative to the two positive-atom
/// operands that `bdd_and_inner` already validated.
///
/// `Left` / `Right` select one of the two validated operand handles for
/// the caller to reuse; `Resolved` carries a freshly constructed handle
/// by convention (the merge arms only return ctx-built results), but the
/// variant itself does not enforce which ctx minted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtomMerge {
    Left,
    Right,
    Resolved(Type),
}

/// Per-kind merge for two same-kind positive single-atom branches.
///
/// Child merges share the caller's apply cache and branch reducer, so a
/// compound intersection with repeated child pairs (tuple elements, cons
/// cells) reuses one scratch set for the whole outer operation instead of
/// building fresh tables per component.
fn merge_same_kind_atoms(
    ctx: &TypeCtx,
    a: &AtomKind,
    b: &AtomKind,
    cache: &mut ApplyCacheBin,
    branch_reducer: &mut BranchReducer,
) -> Option<AtomMerge> {
    use AtomKind as A;
    use AtomMerge::{Left, Resolved, Right};
    match (a, b) {
        // Comparator-equal operands (including structurally equal maps,
        // whose `cmp_atom` order compares every field `MapShape` equality
        // does) reuse the left operand here; every arm below only sees
        // distinct operands.
        (x, y) if atoms_equal(x, y) => Some(Left),

        // Distinct atom literals are disjoint; distinct float bit
        // patterns too (`cmp_atom` canonicalises NaN the same way
        // `FloatLit` equality does).
        (A::AtomLit(_), A::AtomLit(_)) => Some(Resolved(ctx.none())),
        (A::AtomAny, A::AtomLit(_)) => Some(Right),
        (A::AtomLit(_), A::AtomAny) => Some(Left),

        (A::IntRange(x), A::IntRange(y)) => {
            if int_range_disjoint(*x, *y) {
                Some(Resolved(ctx.none()))
            } else {
                let lo = max_bound(x.low, y.low);
                let hi = min_bound(x.high, y.high);
                if bound_le(lo, hi) {
                    Some(Resolved(ctx.int_range(IntRange { low: lo, high: hi })))
                } else {
                    Some(Resolved(ctx.none()))
                }
            }
        }

        (A::FloatLit(_), A::FloatLit(_)) => Some(Resolved(ctx.none())),
        (A::Float, A::FloatLit(_)) => Some(Right),
        (A::FloatLit(_), A::Float) => Some(Left),

        (A::Tuple(xs), A::Tuple(ys)) => {
            if xs.len() != ys.len() {
                Some(Resolved(ctx.none()))
            } else {
                let mut merged: Vec<Type> = Vec::with_capacity(xs.len());
                for (x, y) in xs.iter().zip(ys.iter()) {
                    let m = bdd_and_inner(ctx, *x, *y, cache, branch_reducer);
                    if ctx.is_false(m) {
                        return Some(Resolved(ctx.none()));
                    }
                    merged.push(m);
                }
                Some(Resolved(ctx.tuple(merged)))
            }
        }
        (A::TupleAny, A::Tuple(_)) => Some(Right),
        (A::Tuple(_), A::TupleAny) => Some(Left),

        (A::Cons(h1, t1), A::Cons(h2, t2)) => {
            let h = bdd_and_inner(ctx, *h1, *h2, cache, branch_reducer);
            let t = bdd_and_inner(ctx, *t1, *t2, cache, branch_reducer);
            if ctx.is_false(h) || ctx.is_false(t) {
                Some(Resolved(ctx.none()))
            } else {
                Some(Resolved(ctx.cons(h, t)))
            }
        }

        (A::ProperList(e1), A::ProperList(e2)) => {
            let merged = bdd_and_inner(ctx, *e1, *e2, cache, branch_reducer);
            Some(Resolved(ctx.proper_list(merged)))
        }

        // EmptyList ∩ ProperList(_) = EmptyList (the empty list is a
        // vacuous member of every proper-list type).
        (A::EmptyList, A::ProperList(_)) | (A::ProperList(_), A::EmptyList) => {
            Some(if matches!(a, A::EmptyList) {
                Left
            } else {
                Right
            })
        }

        // EmptyList ∩ Cons(_, _) = none() (mutually exclusive shapes).
        (A::EmptyList, A::Cons(_, _)) | (A::Cons(_, _), A::EmptyList) => Some(Resolved(ctx.none())),

        // Cons(H, T) ∩ ProperList(E) = Cons(H ∩ E, T ∩ ProperList(E)).
        (A::Cons(h, t), A::ProperList(e)) | (A::ProperList(e), A::Cons(h, t)) => {
            let new_h = bdd_and_inner(ctx, *h, *e, cache, branch_reducer);
            let pl_e = ctx.proper_list(*e);
            let new_t = bdd_and_inner(ctx, *t, pl_e, cache, branch_reducer);
            if ctx.is_false(new_h) || ctx.is_false(new_t) {
                Some(Resolved(ctx.none()))
            } else {
                Some(Resolved(ctx.cons(new_h, new_t)))
            }
        }

        // ImproperList(H, T) = mu X. T | Cons(H, X). Every intersection
        // involving it (including ImproperList ∩ ImproperList) defers to
        // the leaf rather than collapsing eagerly. An eager componentwise
        // collapse `ImproperList(H1∩H2, T1∩T2)` is set-correct but mints a
        // fresh atom node, so `a ∩ (a ∩ b)` and `a ∩ b` reach different
        // canonical handles -- breaking the index-equality absorption
        // invariant the proptest campaign checks. Mirrors the Function ∩
        // Function deferral: keep both atoms in the line and let
        // `check_list_kind` decide emptiness/subtype via the unfold.
        (A::ImproperList(_), A::ImproperList(_))
        | (A::ImproperList(_), A::EmptyList)
        | (A::EmptyList, A::ImproperList(_))
        | (A::ImproperList(_), A::Cons(_, _))
        | (A::Cons(_, _), A::ImproperList(_))
        | (A::ImproperList(_), A::ProperList(_))
        | (A::ProperList(_), A::ImproperList(_)) => None,

        (A::Param(_), A::Param(_)) => None,

        (A::Map(_), A::Map(_)) => None,

        (A::Function(d1, _), A::Function(d2, _)) => {
            // Distinct arities are disjoint; equal arities are left as a
            // two-level branch so the Frisch tally rule sees the original
            // arrows in the line.
            if d1.len() != d2.len() {
                Some(Resolved(ctx.none()))
            } else {
                None
            }
        }
        (A::FunctionAny, A::Function(_, _)) => Some(Right),
        (A::Function(_, _), A::FunctionAny) => Some(Left),
        // FunctionAnyArity ∩ FunctionAny = FunctionAnyArity (more specific).
        (A::FunctionAny, A::FunctionAnyArity(_)) => Some(Right),
        (A::FunctionAnyArity(_), A::FunctionAny) => Some(Left),
        // FunctionAnyArity(R1) ∩ FunctionAnyArity(R2) = FunctionAnyArity(R1 ∩ R2).
        // Safe to collapse here: both atoms are FunctionAnyArity, no
        // concrete arrows in play, so there is no Frisch-canonicalization
        // gap (Function ∩ Function defers to the line so the leaf sees
        // the original arrows; FunctionAnyArity is its own discriminator
        // and the simplification preserves canonical form). A literal
        // none() range can collapse immediately. Semantically empty but
        // non-canonical ranges are decided by `check_function_kind`,
        // which has the assumptions/current-module context needed by
        // the emptiness walk.
        (A::FunctionAnyArity(r1), A::FunctionAnyArity(r2)) => {
            let r = bdd_and_inner(ctx, *r1, *r2, cache, branch_reducer);
            if ctx.is_false(r) {
                Some(Resolved(ctx.none()))
            } else {
                Some(Resolved(ctx.function_any_arity(r)))
            }
        }
        // Function ∩ FunctionAnyArity: defer to the line / Frisch, mirroring
        // the same-arity Function ∩ Function rule. Collapsing eagerly here
        // would produce a different canonical form than building the same
        // line via repeated intersections (`a ∩ (a ∩ b)` vs `a ∩ b`),
        // breaking absorption-style invariants the proptest campaign
        // verifies. `check_function_kind`'s range-ceiling logic handles
        // the FunctionAnyArity contribution during emptiness deciding.
        (A::FunctionAnyArity(_), A::Function(_, _)) => None,
        (A::Function(_, _), A::FunctionAnyArity(_)) => None,

        (A::Bitstring { .. }, A::Bitstring { .. }) => None,

        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use erly_symbols::Atom;
    use proptest::prelude::*;

    use super::*;
    use crate::kind::{FloatLit, IntBound, MapShape};

    #[test]
    fn apply_and_substitution_keep_tuple_decisions_ordered() {
        let ctx = TypeCtx::new();
        let range = |low, high| {
            ctx.int_range(IntRange {
                low: IntBound::Value(low),
                high: IntBound::Value(high),
            })
        };
        let narrow = ctx.tuple(vec![range(2, 3)]);
        let root = ctx.tuple(vec![range(3, 3)]);
        let a = ctx.tuple(vec![range(1, 3)]);
        let b = ctx.tuple(vec![range(2, 4)]);
        let applied = ctx.intersection_pair(ctx.union_pair(root, a), b);
        assert_ordered(&ctx, applied);

        let generic = ctx.union_pair(root, ctx.param(0));
        let substituted = crate::substitute_params_at_indices(&ctx, generic, &[narrow]);
        assert_ordered(&ctx, substituted);
        assert_eq!(substituted, ctx.union_pair(root, narrow));
    }

    fn assert_ordered(ctx: &TypeCtx, t: Type) {
        if let BddNode::Branch {
            atom,
            if_in,
            if_out,
        } = ctx.node(t)
        {
            for child in [if_in, if_out] {
                if let BddNode::Branch {
                    atom: child_atom, ..
                } = ctx.node(child)
                {
                    assert_eq!(
                        cmp_atom(&atom, &child_atom),
                        Ordering::Less,
                        "{atom:?} before {child_atom:?}"
                    );
                    assert_ordered(ctx, child);
                }
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn reused_restriction_scratch_matches_fresh_tables(
            graph in prop::collection::vec(
                (0u8..5, any::<u16>(), any::<u16>()),
                0..64,
            ),
            reductions in prop::collection::vec(
                (0u8..5, any::<u16>(), any::<u16>()),
                1..64,
            ),
        ) {
            let ctx = TypeCtx::new();
            let mut nodes = shared_bdd(&ctx, &graph);
            let mut reducer = BranchReducer::default();

            for (atom, if_in, if_out) in reductions {
                let atom = test_atom(atom);
                let if_in = nodes[usize::from(if_in) % nodes.len()];
                let if_out = nodes[usize::from(if_out) % nodes.len()];

                let expected =
                    mk_branch_fresh_tables_reference(&ctx, atom.clone(), if_in, if_out);
                let actual = reducer.mk_branch(&ctx, atom, if_in, if_out);

                prop_assert_eq!(actual, expected);
                nodes.push(actual);
            }
        }

        #[test]
        fn operand_reuse_matches_former_reinterning_for_both_orders(
            selector in 0_u8..7,
            width in 1_usize..96,
            reverse in any::<bool>(),
        ) {
            let ctx = TypeCtx::new();
            let (mut left, mut right) = representative_merge_pair(&ctx, selector, width);
            if reverse {
                std::mem::swap(&mut left, &mut right);
            }
            let left_atom = bare_positive_atom(&ctx, left);
            let right_atom = bare_positive_atom(&ctx, right);

            let expected =
                merge_existing_operand_reference(&ctx, &left_atom, &right_atom)
                    .expect("representative pair must merge");
            let mut cache = ApplyCacheBin::new();
            let mut reducer = BranchReducer::default();
            let actual = resolve_atom_merge(
                merge_same_kind_atoms(
                    &ctx,
                    &left_atom,
                    &right_atom,
                    &mut cache,
                    &mut reducer,
                )
                .expect("representative pair must merge"),
                left,
                right,
            );

            prop_assert_eq!(actual, expected);
        }
    }

    #[test]
    fn terminal_children_do_not_allocate_restriction_scratch() {
        let ctx = TypeCtx::new();
        let mut reducer = BranchReducer::default();

        for selector in 0..5 {
            reducer.mk_branch(&ctx, test_atom(selector), ctx.any(), ctx.none());
        }

        assert_eq!(reducer.restrict_cache.capacity(), 0);
    }

    #[test]
    fn branch_reductions_reuse_restriction_scratch_capacity() {
        let ctx = TypeCtx::new();
        // Both children give the AtomAny constraint real restriction
        // work regardless of child equality: the tuple child is decided
        // false by the outer atom (its true-branch restricts to none())
        // and the pid child survives restriction untouched. The reduced
        // branch then collapses to the pid child (pid is disjoint from
        // atom_any), but only after both children were walked and cached.
        let tuple_child = ctx.intern(BddNode::Branch {
            atom: AtomKind::TupleAny,
            if_in: ctx.any(),
            if_out: ctx.none(),
        });
        let pid_child = ctx.intern(BddNode::Branch {
            atom: AtomKind::Pid,
            if_in: ctx.any(),
            if_out: ctx.none(),
        });
        let mut reducer = BranchReducer::default();

        reducer.mk_branch(&ctx, AtomKind::AtomAny, tuple_child, pid_child);
        let initial_capacity = reducer.restrict_cache.capacity();
        assert!(initial_capacity > 0);

        for _ in 0..128 {
            reducer.mk_branch(&ctx, AtomKind::AtomAny, tuple_child, pid_child);
            assert_eq!(reducer.restrict_cache.capacity(), initial_capacity);
        }
    }

    #[test]
    fn distinct_atom_and_float_literals_merge_to_none() {
        let ctx = TypeCtx::new();
        let ok = ctx.atom_lit(Atom::known("ok"));
        let err = ctx.atom_lit(Atom::known("error"));
        assert_eq!(bdd_and(&ctx, ok, err), ctx.none());
        assert_eq!(bdd_and(&ctx, err, ok), ctx.none());

        let f1 = ctx.positive_atom(AtomKind::FloatLit(FloatLit(1.25)));
        let f2 = ctx.positive_atom(AtomKind::FloatLit(FloatLit(2.5)));
        assert_eq!(bdd_and(&ctx, f1, f2), ctx.none());
        assert_eq!(bdd_and(&ctx, f2, f1), ctx.none());
    }

    #[test]
    fn all_nan_payloads_are_one_float_literal_operand() {
        let ctx = TypeCtx::new();
        let a = ctx.positive_atom(AtomKind::FloatLit(FloatLit(f64::NAN)));
        // A differently-payloaded NaN interns to the same canonical
        // handle, so the intersection reuses the operand instead of
        // collapsing to none().
        let b = ctx.positive_atom(AtomKind::FloatLit(FloatLit(f64::from_bits(
            0xfff8_0000_0000_0001,
        ))));
        assert_eq!(b, a);
        assert_eq!(bdd_and(&ctx, a, b), a);
    }

    #[test]
    fn compound_specificity_intersections_reuse_operand_handles() {
        let ctx = TypeCtx::new();
        let tuple = ctx.tuple(vec![ctx.integer(); 256]);
        let tuple_any = ctx.tuple_any();
        assert_eq!(bdd_and(&ctx, tuple_any, tuple), tuple);
        assert_eq!(bdd_and(&ctx, tuple, tuple_any), tuple);

        let function = ctx.function(vec![ctx.integer(); 64], ctx.atom_any());
        let function_any = ctx.function_any();
        assert_eq!(bdd_and(&ctx, function_any, function), function);
        assert_eq!(bdd_and(&ctx, function, function_any), function);

        let any_arity = ctx.function_any_arity(ctx.integer());
        assert_eq!(bdd_and(&ctx, function_any, any_arity), any_arity);
        assert_eq!(bdd_and(&ctx, any_arity, function_any), any_arity);
    }

    #[test]
    fn operand_reuse_requires_bare_positive_branch_children() {
        let ctx = TypeCtx::new();
        let atom_any = ctx.atom_any();
        let ok = ctx.atom_lit(Atom::known("ok"));
        let constrained = ctx.intern(BddNode::Branch {
            atom: AtomKind::AtomAny,
            if_in: ok,
            if_out: ctx.none(),
        });

        assert_eq!(bdd_and(&ctx, atom_any, constrained), ok);
        assert_eq!(bdd_and(&ctx, constrained, atom_any), ok);
        assert_ne!(constrained, atom_any);
    }

    fn representative_merge_pair(ctx: &TypeCtx, selector: u8, width: usize) -> (Type, Type) {
        match selector % 7 {
            0 => (ctx.atom_any(), ctx.atom_lit(Atom::known("specific"))),
            1 => (
                ctx.float(),
                ctx.positive_atom(AtomKind::FloatLit(FloatLit(1.25))),
            ),
            2 => (ctx.tuple_any(), ctx.tuple(vec![ctx.integer(); width])),
            3 => (
                ctx.function_any(),
                ctx.function(vec![ctx.integer(); width], ctx.atom_any()),
            ),
            4 => (ctx.function_any(), ctx.function_any_arity(ctx.integer())),
            5 => (ctx.empty_list(), ctx.proper_list(ctx.integer())),
            _ => {
                let map = ctx.map_with_shape(MapShape {
                    required: vec![(ctx.atom_lit(Atom::known("key")), ctx.integer())],
                    optional: Vec::new(),
                    rest: None,
                });
                (map, map)
            }
        }
    }

    fn bare_positive_atom(ctx: &TypeCtx, ty: Type) -> AtomKind {
        match ctx.node(ty) {
            BddNode::Branch {
                atom,
                if_in,
                if_out,
            } if ctx.is_true(if_in) && ctx.is_false(if_out) => atom,
            node => panic!("expected bare positive atom, got {node:?}"),
        }
    }

    fn resolve_atom_merge(merge: AtomMerge, left: Type, right: Type) -> Type {
        match merge {
            AtomMerge::Left => left,
            AtomMerge::Right => right,
            AtomMerge::Resolved(merged) => merged,
        }
    }

    /// The former implementation for every path now selecting an existing
    /// operand: clone the selected atom and re-intern its positive branch.
    fn merge_existing_operand_reference(
        ctx: &TypeCtx,
        left: &AtomKind,
        right: &AtomKind,
    ) -> Option<Type> {
        use AtomKind as A;
        match (left, right) {
            (x, y) if atoms_equal(x, y) => Some(ctx.positive_atom(x.clone())),
            (A::AtomAny, A::AtomLit(_)) => Some(ctx.positive_atom(right.clone())),
            (A::AtomLit(_), A::AtomAny) => Some(ctx.positive_atom(left.clone())),
            (A::Float, A::FloatLit(_)) => Some(ctx.positive_atom(right.clone())),
            (A::FloatLit(_), A::Float) => Some(ctx.positive_atom(left.clone())),
            (A::TupleAny, A::Tuple(_)) => Some(ctx.positive_atom(right.clone())),
            (A::Tuple(_), A::TupleAny) => Some(ctx.positive_atom(left.clone())),
            (A::EmptyList, A::ProperList(_)) | (A::ProperList(_), A::EmptyList) => {
                Some(ctx.empty_list())
            }
            (A::FunctionAny, A::Function(_, _)) | (A::FunctionAny, A::FunctionAnyArity(_)) => {
                Some(ctx.positive_atom(right.clone()))
            }
            (A::Function(_, _), A::FunctionAny) | (A::FunctionAnyArity(_), A::FunctionAny) => {
                Some(ctx.positive_atom(left.clone()))
            }
            _ => None,
        }
    }

    fn shared_bdd(ctx: &TypeCtx, specs: &[(u8, u16, u16)]) -> Vec<Type> {
        let mut nodes = vec![ctx.none(), ctx.any()];
        for (atom, if_in, if_out) in specs {
            let if_in = nodes[usize::from(*if_in) % nodes.len()];
            let if_out = nodes[usize::from(*if_out) % nodes.len()];
            nodes.push(ctx.intern(BddNode::Branch {
                atom: test_atom(*atom),
                if_in,
                if_out,
            }));
        }
        nodes
    }

    fn test_atom(selector: u8) -> AtomKind {
        match selector {
            0 => AtomKind::AtomAny,
            1 => AtomKind::IntRange(IntRange {
                low: IntBound::Value(-4),
                high: IntBound::Value(4),
            }),
            2 => AtomKind::TupleAny,
            3 => AtomKind::FunctionAny,
            _ => AtomKind::Pid,
        }
    }

    /// The former `mk_branch` cache lifecycle: two fresh restriction
    /// tables for every branch reduction.
    fn mk_branch_fresh_tables_reference(
        ctx: &TypeCtx,
        atom: AtomKind,
        if_in: Type,
        if_out: Type,
    ) -> Type {
        let mut cache_in = ApplyCacheUn::new();
        let simplified_in = restrict_under_atom(ctx, if_in, &atom, true, &mut cache_in);
        let mut cache_out = ApplyCacheUn::new();
        let simplified_out = restrict_under_atom(ctx, if_out, &atom, false, &mut cache_out);
        finish_branch(ctx, atom, simplified_in, simplified_out)
    }
}
