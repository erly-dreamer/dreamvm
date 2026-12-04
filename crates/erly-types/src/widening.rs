//! Widening parameters and the bounded expand-limit guards.
//!
//! Widening keeps BDD operations from blowing up and (for a downstream
//! solver) keeps fixpoint iteration terminating on growing types. The
//! five knobs:
//!
//! - `set_size_limit`: union-of-singletons size at which we collapse to
//!   the covering kind (e.g. a 33-element atom union becomes `atom()`).
//! - `tuple_arity_widen`: when tuple types in a union span more distinct
//!   arities, collapse to the general `tuple()`.
//! - `expand_depth`: max depth of recursive user-type unfolding.
//! - `expand_limit`: max BDD-node count during a single lattice op.
//! - `solver_iteration_limit`: max fixpoint iterations before a
//!   caller's solver widens. Carried for the caller; the lattice does
//!   not run a solver.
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
    /// Maximum finite set cardinality before widening.
    pub set_size_limit: u32,
    /// Maximum distinct tuple arity variants before widening.
    pub tuple_arity_widen: u32,
    /// Maximum recursive type unfolding depth.
    pub expand_depth: u32,
    /// Maximum total BDD nodes allocated during expansion.
    pub expand_limit: u32,
    /// Solver fixed-point iteration budget.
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
    /// of `0` is treated as uncapped.
    pub(crate) fn enter(ctx: &'ctx TypeCtx) -> Option<Self> {
        let cap = ctx.widening().expand_depth;
        if cap == 0 {
            return Some(ExpandDepthGuard { ctx });
        }
        let depth = ctx.expand_depth.get();
        if depth >= cap {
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

/// Bump the per-op BDD-node-count counter. Called from `bdd_and` /
/// `bdd_or` for each new branch decision so the top-level guard can decide
/// when the `expand_limit` cap is tripped. No-op when the cap is `0`
/// (uncapped), which avoids touching the cell on the common path.
pub(crate) fn bump_node_count(ctx: &TypeCtx) {
    if ctx.widening().expand_limit == 0 {
        return;
    }
    let prev = ctx.bdd_node_count.get();
    ctx.bdd_node_count.set(prev.saturating_add(1));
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
        let cap = self.ctx.widening().expand_limit;
        if cap == 0 {
            return false;
        }
        self.ctx.bdd_node_count.get() > cap
    }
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
pub(crate) fn widen_union_inputs(ctx: &TypeCtx, types: Vec<Type>) -> Vec<Type> {
    let params = ctx.widening();
    if params.set_size_limit == 0 && params.tuple_arity_widen == 0 {
        return types;
    }

    let mut atom_lit_indices: Vec<usize> = Vec::new();
    let mut tuple_arity_indices: Vec<(usize, usize)> = Vec::new();
    for (i, t) in types.iter().enumerate() {
        match singleton_classify(ctx, *t) {
            Some(SingletonKind::AtomLit) => atom_lit_indices.push(i),
            Some(SingletonKind::Tuple(arity)) => tuple_arity_indices.push((i, arity)),
            _ => {}
        }
    }

    let widen_atoms =
        params.set_size_limit != 0 && atom_lit_indices.len() as u32 > params.set_size_limit;
    let distinct_arities: std::collections::BTreeSet<usize> =
        tuple_arity_indices.iter().map(|(_, a)| *a).collect();
    let widen_tuples =
        params.tuple_arity_widen != 0 && distinct_arities.len() as u32 > params.tuple_arity_widen;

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
/// configured limit is one: either both inputs are atom literals, or
/// they are fixed tuples of two distinct arities. This preserves the
/// n-ary entry point's exact counting semantics, including duplicate
/// atom-literal operands.
pub(crate) fn widen_union_pair(ctx: &TypeCtx, a: Type, b: Type) -> Option<Type> {
    let params = ctx.widening();
    if params.set_size_limit != 1 && params.tuple_arity_widen != 1 {
        return None;
    }
    let a_kind = singleton_classify(ctx, a);
    let b_kind = singleton_classify(ctx, b);

    if params.set_size_limit == 1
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
