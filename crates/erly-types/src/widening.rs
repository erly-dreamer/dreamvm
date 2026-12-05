//! Widening parameters and the bounded expand-limit guards.
//!
//! Widening keeps BDD operations from blowing up and (for a downstream
//! solver) keeps fixpoint iteration terminating on growing types. The
//! five knobs:
//!
//! - `set_size_limit`: distinct-atom-literal count at which a union's
//!   immediate singleton operands collapse to the covering kind `atom()`
//!   (e.g. a 33-distinct-literal union becomes `atom()`). `0` disables
//!   the collapse.
//! - `tuple_arity_widen`: distinct tuple arities at which a union's
//!   immediate fixed-arity tuple operands collapse to the general
//!   `tuple()`. `0` disables the collapse.
//! - `expand_depth`: max depth of recursive user-type unfolding. `0` is
//!   uncapped.
//! - `expand_limit`: max BDD-apply work budget (charged per uncached
//!   recursive apply visit) for a single lattice operation. `0` is
//!   uncapped.
//! - `solver_iteration_limit`: max fixpoint iterations before a
//!   caller's solver widens. Carried for the caller; the lattice does
//!   not run a solver and assigns no zero-policy here.
//!
//! Operand scope of the convergence knobs: the pre-reduction pass sees
//! only the *immediate* operands of one n-ary [`TypeCtx::union`] call —
//! it inspects each operand's BDD root, skips compound shapes, and
//! retains operands that were already joined into a union before the
//! call. A collection of singleton atoms split across nested `union`
//! calls can therefore stay explicit where one flat call of the same
//! members would widen.
//!
//! Scope of the budget knob: every standalone binary `sup` / `inf` /
//! subtype / emptiness entry owns its counter for the duration of that
//! call, resetting on entry and drop. An n-ary union / intersection
//! reduces through repeated binary calls, so its budget applies per
//! binary step, not cumulatively; a nested call under an already-owning
//! operation shares that operation's counter. Only calls inside such an
//! owning (or nested) scope charge and enforce the budget: the raw apply
//! primitives used by fixed constructors and by callers building operands
//! before the first bounded op run uncharged, so a ctx with a small cap
//! still constructs precise types.
//!
//! These knobs are configuration the [`TypeCtx`] is built with
//! ([`TypeCtx::with_widening`]); the expand-depth / expand-limit knobs are
//! enforced here, the convergence knobs are applied during `union`
//! construction, and the solver-iteration knob is the caller's to read.
//! The limit state lives on the ctx ([`TypeCtx`] `expand_depth` /
//! `bdd_node_count` / `bdd_op_toplevel`).

use crate::bdd::node::BddNode;
use crate::ctx::{Type, TypeCtx};
use crate::kind::AtomKind;

/// Five-knob widening configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WideningParams {
    /// Maximum distinct atom-literal operands in one union before the
    /// atom singleton operands collapse to `atom()`. `0` disables the
    /// collapse.
    pub set_size_limit: u32,
    /// Maximum distinct tuple arity variants in one union before the
    /// tuple operands collapse to `tuple()`. `0` disables the collapse.
    pub tuple_arity_widen: u32,
    /// Maximum recursive type unfolding depth. `0` is uncapped.
    pub expand_depth: u32,
    /// Maximum BDD-apply work budget for a single lattice operation,
    /// charged per uncached recursive apply visit. `0` is uncapped.
    pub expand_limit: u32,
    /// Solver fixed-point iteration budget. Carried for the caller; the
    /// lattice does not run a solver.
    pub solver_iteration_limit: u32,
}

/// A named preset that maps to a fixed [`WideningParams`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WideningPreset {
    /// Aggressive widening for fast convergence.
    Tight,
    /// Balanced default widening thresholds.
    Default,
    /// Permissive thresholds retaining larger unions and deeper expansion.
    Loose,
    /// Thresholds tuned for Dialyzer compatibility.
    DialyzerCompat,
}

impl WideningPreset {
    /// Return the concrete [`WideningParams`] for this preset.
    pub fn params(self) -> WideningParams {
        match self {
            WideningPreset::Tight => WideningParams {
                set_size_limit: 8,
                tuple_arity_widen: 4,
                expand_depth: 8,
                expand_limit: 5_000,
                solver_iteration_limit: 5,
            },
            WideningPreset::Default => WideningParams {
                set_size_limit: 32,
                tuple_arity_widen: 16,
                expand_depth: 32,
                expand_limit: 50_000,
                solver_iteration_limit: 20,
            },
            WideningPreset::Loose => WideningParams {
                set_size_limit: 128,
                tuple_arity_widen: 64,
                expand_depth: 64,
                expand_limit: 200_000,
                solver_iteration_limit: 100,
            },
            // Mirrors OTP `erl_types.erl` constants (?SET_LIMIT 13,
            // ?TUPLE_ARITY_LIMIT 8, ?EXPAND_LIMIT 10000).
            WideningPreset::DialyzerCompat => WideningParams {
                set_size_limit: 13,
                tuple_arity_widen: 8,
                expand_depth: 16,
                expand_limit: 10_000,
                solver_iteration_limit: 10,
            },
        }
    }
}

impl Default for WideningParams {
    fn default() -> Self {
        WideningPreset::Default.params()
    }
}

/// RAII guard for the recursive-expansion depth counter. Returns
/// `Some(_)` when descent is permitted (counter incremented); returns
/// `None` when the configured `expand_depth` cap has already been
/// reached. Callers honour `None` by returning a conservative answer.
pub(crate) struct ExpandDepthGuard<'ctx> {
    ctx: &'ctx TypeCtx,
}

impl<'ctx> ExpandDepthGuard<'ctx> {
    /// Try to enter a recursive expansion. Returns `Some(guard)` when the
    /// `expand_depth` cap permits another level, `None` otherwise. A cap
    /// of `0` is treated as uncapped. A refused entry records the
    /// inconclusive descent in the ctx's `bdd_unfold_gave_up` flag so
    /// enclosing subset proofs can give up instead of reading the
    /// conservative `false` as a decided "inhabited" (the flag resets at
    /// the next `is_empty_bdd` entry).
    pub(crate) fn enter(ctx: &'ctx TypeCtx) -> Option<Self> {
        let cap = ctx.widening().expand_depth;
        if cap == 0 {
            return Some(ExpandDepthGuard { ctx });
        }
        let depth = ctx.expand_depth.get();
        if depth >= cap {
            ctx.bdd_unfold_gave_up.set(true);
            None
        } else {
            ctx.expand_depth.set(depth + 1);
            Some(ExpandDepthGuard { ctx })
        }
    }
}

impl Drop for ExpandDepthGuard<'_> {
    fn drop(&mut self) {
        let cap = self.ctx.widening().expand_depth;
        if cap != 0 {
            let depth = self.ctx.expand_depth.get();
            self.ctx.expand_depth.set(depth.saturating_sub(1));
        }
    }
}

/// Bump the per-op BDD work counter. Called from `bdd_and` / `bdd_or`
/// for each uncached recursive visit so the top-level guard can decide
/// when the `expand_limit` cap is tripped. Charges only while a
/// [`BddOpScope`] is alive (the flag it installs): a raw apply visit
/// outside any bounded operation runs uncharged, because nothing owns a
/// counter to reset or consult there.
pub(crate) fn bump_node_count(ctx: &TypeCtx) {
    if ctx.bdd_op_toplevel.get() {
        let prev = ctx.bdd_node_count.get();
        ctx.bdd_node_count.set(prev.saturating_add(1));
    }
}

/// Top-level scope guard for a bounded lattice operation. The
/// type-valued ops (`sup` / `inf`) and the boolean queries
/// (`is_subtype_in` / `is_empty_in`) all enter here; the former fall
/// back to `any()` over the limit, the latter to `false`.
/// Exactly one guard is "owning" per top-level call; it resets the node
/// counter on entry and clears the toplevel flag on drop.
pub(crate) struct BddOpScope<'ctx> {
    ctx: &'ctx TypeCtx,
    is_toplevel: bool,
}

impl<'ctx> BddOpScope<'ctx> {
    /// Mark the entry of a bounded lattice operation (`sup`, `inf`,
    /// `is_subtype_in`, or `is_empty_in`). The first call captures the
    /// toplevel role and resets the counter; nested entries return a
    /// non-owning guard. A cap of `0` makes the scope a cheap no-op.
    pub(crate) fn enter(ctx: &'ctx TypeCtx) -> Self {
        if ctx.widening().expand_limit == 0 {
            return BddOpScope {
                ctx,
                is_toplevel: false,
            };
        }
        let was_toplevel = ctx.bdd_op_toplevel.replace(true);
        if !was_toplevel {
            ctx.bdd_node_count.set(0);
            BddOpScope {
                ctx,
                is_toplevel: true,
            }
        } else {
            BddOpScope {
                ctx,
                is_toplevel: false,
            }
        }
    }

    /// `true` when the configured `expand_limit` has been exceeded by the
    /// in-flight op. Callers honour by returning a conservative `any()`.
    pub(crate) fn over_limit(&self) -> bool {
        over_node_budget(self.ctx)
    }
}

/// `true` when an owning operation scope is in flight and its counter
/// has exceeded the configured `expand_limit` cap (`false` unconditionally
/// outside a scope, where raw apply callers run uncharged). Recursive
/// apply walkers consult this to stop expanding past the budget; the
/// enclosing op's wrapper discards the over-budget result.
pub(crate) fn over_node_budget(ctx: &TypeCtx) -> bool {
    let cap = ctx.widening().expand_limit;
    cap != 0 && ctx.bdd_op_toplevel.get() && ctx.bdd_node_count.get() > cap
}

impl Drop for BddOpScope<'_> {
    fn drop(&mut self) {
        if self.is_toplevel {
            self.ctx.bdd_op_toplevel.set(false);
            self.ctx.bdd_node_count.set(0);
        }
    }
}

// ---------------------------------------------------------------------
// Pre-reduction widening for `union` inputs
//
// `set_size_limit` and `tuple_arity_widen` are most cheaply applied
// before the input vector is fed through the BDD reducer: a single pass
// classifies each operand as an atom-literal singleton, a fixed-arity
// tuple singleton, or "anything else", then collapses the over-budget
// kinds to their kind-top. This avoids constructing a large BDD only to
// immediately discard it. The classifier inspects only the BDD root;
// richer shapes bypass widening and reduce unchanged.
// ---------------------------------------------------------------------

/// Pre-reduction widening for the input to [`TypeCtx::union`]. Returns the
/// (possibly modified) input vector ready for the balanced reducer.
///
/// Only the kind whose cap is active is classified, and the atom-literal
/// count is the number of *distinct* literals (bare positive branches of
/// the same atom intern to one handle, so handle equality is literal
/// equality), matching the documented "more distinct atom literals"
/// contract.
pub(crate) fn widen_union_inputs(ctx: &TypeCtx, types: Vec<Type>) -> Vec<Type> {
    let params = ctx.widening();
    if params.set_size_limit == 0 && params.tuple_arity_widen == 0 {
        return types;
    }

    let classify_atoms = params.set_size_limit != 0;
    let classify_tuples = params.tuple_arity_widen != 0;
    let mut atom_lit_indices: Vec<usize> = Vec::new();
    let mut tuple_arity_indices: Vec<(usize, usize)> = Vec::new();
    for (i, t) in types.iter().enumerate() {
        match singleton_classify(ctx, *t) {
            Some(SingletonKind::AtomLit) if classify_atoms => atom_lit_indices.push(i),
            Some(SingletonKind::Tuple(arity)) if classify_tuples => {
                tuple_arity_indices.push((i, arity))
            }
            _ => {}
        }
    }

    let widen_atoms = classify_atoms && {
        let distinct: std::collections::HashSet<Type> =
            atom_lit_indices.iter().map(|&i| types[i]).collect();
        distinct.len() > params.set_size_limit as usize
    };
    let distinct_arities: std::collections::BTreeSet<usize> =
        tuple_arity_indices.iter().map(|(_, a)| *a).collect();
    let widen_tuples =
        classify_tuples && distinct_arities.len() > params.tuple_arity_widen as usize;

    if !widen_atoms && !widen_tuples {
        return types;
    }

    let strip_atoms: std::collections::HashSet<usize> = if widen_atoms {
        atom_lit_indices.iter().copied().collect()
    } else {
        std::collections::HashSet::new()
    };
    let strip_tuples: std::collections::HashSet<usize> = if widen_tuples {
        tuple_arity_indices.iter().map(|(i, _)| *i).collect()
    } else {
        std::collections::HashSet::new()
    };

    let mut result: Vec<Type> =
        Vec::with_capacity(types.len() - strip_atoms.len() - strip_tuples.len() + 2);
    for (i, t) in types.into_iter().enumerate() {
        if strip_atoms.contains(&i) || strip_tuples.contains(&i) {
            continue;
        }
        result.push(t);
    }
    if widen_atoms {
        result.push(ctx.atom_any());
    }
    if widen_tuples {
        result.push(ctx.tuple_any());
    }
    result
}

/// Two-operand form of [`widen_union_inputs`], used by internal
/// constructors that would otherwise allocate a temporary `Vec`.
///
/// With two inputs, convergence widening can only fire when the
/// configured limit is one: two *distinct* atom literals, or fixed
/// tuples of two distinct arities. This preserves the n-ary entry
/// point's distinct-literal counting semantics: repeated operands form
/// a one-member set and stay explicit.
pub(crate) fn widen_union_pair(ctx: &TypeCtx, a: Type, b: Type) -> Option<Type> {
    let params = ctx.widening();
    if params.set_size_limit != 1 && params.tuple_arity_widen != 1 {
        return None;
    }
    let a_kind = singleton_classify(ctx, a);
    let b_kind = singleton_classify(ctx, b);

    if params.set_size_limit == 1
        && a != b
        && a_kind == Some(SingletonKind::AtomLit)
        && b_kind == Some(SingletonKind::AtomLit)
    {
        return Some(ctx.atom_any());
    }
    if params.tuple_arity_widen == 1
        && let (Some(SingletonKind::Tuple(a_arity)), Some(SingletonKind::Tuple(b_arity))) =
            (a_kind, b_kind)
        && a_arity != b_arity
    {
        return Some(ctx.tuple_any());
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SingletonKind {
    AtomLit,
    Tuple(usize),
}

fn singleton_classify(ctx: &TypeCtx, t: Type) -> Option<SingletonKind> {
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
    match atom {
        AtomKind::AtomLit(_) => Some(SingletonKind::AtomLit),
        AtomKind::Tuple(elems) => Some(SingletonKind::Tuple(elems.len())),
        _ => None,
    }
}
