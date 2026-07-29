//! `Param` substitution and in-module opaque expansion for BDD types.
//!
//! When a user-type body references type parameters and the caller
//! supplies argument types, the body is rewritten to substitute the
//! parameters with the supplied types. The substitution walks the BDD and
//! rebuilds it through the apply primitives so the result stays canonical.
//!
//! [`substitute_in_module_opaques`] is the companion: it walks a BDD and
//! replaces every `Opaque(M, T)` atom whose module is `current_module`
//! with the resolved body from the ctx body table. Out-of-module opaques
//! (and nested opaques whose module differs) pass through unchanged. The
//! recursion is memoised to break BDD back-edges and a per-call visiting
//! set short-circuits a recursive opaque body that references itself.

use std::collections::{HashMap, HashSet};

use erly_symbols::{ModuleRef, TypeRef};

use crate::bdd::apply::{bdd_and, bdd_not, bdd_or, mk_branch};
use crate::bdd::node::BddNode;
use crate::ctx::{Type, TypeCtx};
use crate::kind::{AtomKind, ImproperListAtom, MapShape, ParamId};

/// Substitute `Param` atoms in `t` according to `subst`. Parameter IDs not
/// present in the map are preserved as-is. An empty map returns `t` directly.
pub fn substitute_params(ctx: &TypeCtx, t: Type, subst: &HashMap<ParamId, Type>) -> Type {
    if subst.is_empty() {
        return t;
    }

    let mut memo: HashMap<Type, Type> = HashMap::new();
    substitute_inner(ctx, t, subst, &mut memo)
}

/// Helper for the common case where a user-type body uses
/// `Param(ParamId(i))` and the caller supplies arguments by position. An
/// empty argument slice returns `body` directly.
pub fn substitute_params_at_indices(ctx: &TypeCtx, body: Type, args: &[Type]) -> Type {
    if args.is_empty() {
        return body;
    }

    let subst: HashMap<ParamId, Type> = args
        .iter()
        .enumerate()
        .map(|(i, t)| (ParamId(i as u32), *t))
        .collect();
    substitute_params(ctx, body, &subst)
}

fn substitute_inner(
    ctx: &TypeCtx,
    t: Type,
    subst: &HashMap<ParamId, Type>,
    memo: &mut HashMap<Type, Type>,
) -> Type {
    if let Some(v) = memo.get(&t) {
        return *v;
    }
    // Tentatively map t to itself to prevent infinite recursion on a BDD
    // back-edge; the final value is written below.
    memo.insert(t, t);

    let result = match ctx.node(t) {
        BddNode::True => ctx.any(),
        BddNode::False => ctx.none(),
        BddNode::Branch {
            atom,
            if_in,
            if_out,
        } => {
            let new_in = substitute_inner(ctx, if_in, subst, memo);
            let new_out = substitute_inner(ctx, if_out, subst, memo);

            if let AtomKind::Param(p) = &atom
                && let Some(replacement) = subst.get(p).copied()
            {
                let in_branch = bdd_and(ctx, replacement, new_in);
                let neg_replacement = bdd_not(ctx, replacement);
                let out_branch = bdd_and(ctx, neg_replacement, new_out);
                let result = bdd_or(ctx, in_branch, out_branch);
                memo.insert(t, result);
                return result;
            }

            let new_atom = substitute_atom(ctx, &atom, subst, memo);
            mk_branch(ctx, new_atom, new_in, new_out)
        }
    };

    memo.insert(t, result);
    result
}

fn substitute_atom(
    ctx: &TypeCtx,
    atom: &AtomKind,
    subst: &HashMap<ParamId, Type>,
    memo: &mut HashMap<Type, Type>,
) -> AtomKind {
    use AtomKind as A;
    match atom {
        A::Tuple(elems) => A::Tuple(
            elems
                .iter()
                .map(|e| substitute_inner(ctx, *e, subst, memo))
                .collect(),
        ),
        A::Cons(h, t) => A::Cons(
            substitute_inner(ctx, *h, subst, memo),
            substitute_inner(ctx, *t, subst, memo),
        ),
        A::ProperList(e) => A::ProperList(substitute_inner(ctx, *e, subst, memo)),
        A::ImproperList(il) => A::ImproperList(ImproperListAtom::new(
            substitute_inner(ctx, il.head(), subst, memo),
            substitute_inner(ctx, il.term(), subst, memo),
        )),
        A::Function(domain, range) => A::Function(
            domain
                .iter()
                .map(|d| substitute_inner(ctx, *d, subst, memo))
                .collect(),
            substitute_inner(ctx, *range, subst, memo),
        ),
        A::FunctionAnyArity(range) => {
            A::FunctionAnyArity(substitute_inner(ctx, *range, subst, memo))
        }
        A::Map(shape) => A::Map(substitute_map_shape(ctx, shape, subst, memo)),
        A::UserType(r, args) => A::UserType(
            r.clone(),
            args.iter()
                .map(|a| substitute_inner(ctx, *a, subst, memo))
                .collect(),
        ),
        A::Opaque(r, args) => A::Opaque(
            r.clone(),
            args.iter()
                .map(|a| substitute_inner(ctx, *a, subst, memo))
                .collect(),
        ),
        // Atoms with no embedded types pass through unchanged.
        other => other.clone(),
    }
}

fn substitute_map_shape(
    ctx: &TypeCtx,
    shape: &MapShape,
    subst: &HashMap<ParamId, Type>,
    memo: &mut HashMap<Type, Type>,
) -> MapShape {
    MapShape {
        required: shape
            .required
            .iter()
            .map(|(k, v)| {
                (
                    substitute_inner(ctx, *k, subst, memo),
                    substitute_inner(ctx, *v, subst, memo),
                )
            })
            .collect(),
        optional: shape
            .optional
            .iter()
            .map(|(k, v)| {
                (
                    substitute_inner(ctx, *k, subst, memo),
                    substitute_inner(ctx, *v, subst, memo),
                )
            })
            .collect(),
        rest: shape.rest.map(|(k, v)| {
            (
                substitute_inner(ctx, k, subst, memo),
                substitute_inner(ctx, v, subst, memo),
            )
        }),
    }
}

/// Cap on the body-expansion depth in [`substitute_opaques_inner`].
///
/// Decremented only when expanding an `Opaque` body. Structural BDD
/// descent into `if_in` / `if_out` is not counted; those are memoised
/// against re-visits, so their contribution is bounded by the unique BDD
/// nodes reachable from the root. The relevant unbounded path is `-opaque`
/// alias chains; 32 is well past any realistic alias depth, and the
/// conservative fallback (preserve the opaque atom) holds at the limit.
const SUBSTITUTE_DEPTH_LIMIT: u32 = 32;

/// Walk `t` and replace every `Opaque(M, T)` whose module equals
/// `current_module` with the body resolved through the ctx body table.
/// Returns `t` unchanged when no body table is active.
///
/// This is the in-module opaque transparency primitive: a caller
/// analysing module `M` sees `Opaque(M, ...)` as its body directly, so the
/// emptiness machinery operates on the concrete shape rather than the
/// nominal opaque atom. Out-of-module opaques pass through. Body-expansion
/// depth is capped at `SUBSTITUTE_DEPTH_LIMIT`.
pub fn substitute_in_module_opaques(ctx: &TypeCtx, t: Type, current_module: &ModuleRef) -> Type {
    if ctx.no_active_body() {
        return t;
    }
    let mut memo: HashMap<Type, Type> = HashMap::new();
    let mut visiting: HashSet<TypeRef> = HashSet::new();
    substitute_opaques_inner(
        ctx,
        t,
        current_module,
        &mut memo,
        &mut visiting,
        SUBSTITUTE_DEPTH_LIMIT,
    )
}

fn substitute_opaques_inner(
    ctx: &TypeCtx,
    t: Type,
    current_module: &ModuleRef,
    memo: &mut HashMap<Type, Type>,
    visiting: &mut HashSet<TypeRef>,
    depth: u32,
) -> Type {
    if let Some(v) = memo.get(&t) {
        return *v;
    }
    // Depth cap: return `t` unchanged when the budget is exhausted
    // (conservative fallback; the nominal atom passes through to the leaf).
    if depth == 0 {
        memo.insert(t, t);
        return t;
    }
    memo.insert(t, t);

    let result = match ctx.node(t) {
        BddNode::True => ctx.any(),
        BddNode::False => ctx.none(),
        BddNode::Branch {
            atom,
            if_in,
            if_out,
        } => {
            let new_in =
                substitute_opaques_inner(ctx, if_in, current_module, memo, visiting, depth);
            let new_out =
                substitute_opaques_inner(ctx, if_out, current_module, memo, visiting, depth);

            if let AtomKind::Opaque(r, args) = &atom
                && r.module() == current_module
            {
                if visiting.contains(r) {
                    // Recursive opaque body that references itself; keep
                    // the opaque atom so the leaf assumption table sees the
                    // back-edge and converges.
                    let result = mk_branch(ctx, atom.clone(), new_in, new_out);
                    memo.insert(t, result);
                    return result;
                }
                if let Some(body) = ctx.resolve_opaque(r, args.len()) {
                    let substituted_args = if args.is_empty() {
                        body
                    } else {
                        substitute_params_at_indices(ctx, body, args)
                    };
                    visiting.insert(r.clone());
                    let body_with_opaques_substituted = substitute_opaques_inner(
                        ctx,
                        substituted_args,
                        current_module,
                        memo,
                        visiting,
                        depth - 1,
                    );
                    visiting.remove(r);
                    // Replace the opaque atom with the body, weighting the
                    // in / out branches by the body and its negation (same
                    // pattern as Param substitution).
                    let in_branch = bdd_and(ctx, body_with_opaques_substituted, new_in);
                    let neg_body = bdd_not(ctx, body_with_opaques_substituted);
                    let out_branch = bdd_and(ctx, neg_body, new_out);
                    let result = bdd_or(ctx, in_branch, out_branch);
                    memo.insert(t, result);
                    return result;
                }
                // No body available; preserve the opaque atom.
                let result = mk_branch(ctx, atom.clone(), new_in, new_out);
                memo.insert(t, result);
                return result;
            }

            // Recurse into nested types inside the atom (e.g. tuples whose
            // elements include in-module opaques). UserType aliases are NOT
            // eagerly expanded here: their emptiness is decided at line-
            // check time by `leaf::user_types_empty`, which avoids the
            // O(N*M) BDD growth that in-place body expansion caused.
            let new_atom =
                substitute_atom_opaques(ctx, &atom, current_module, memo, visiting, depth);
            mk_branch(ctx, new_atom, new_in, new_out)
        }
    };

    memo.insert(t, result);
    result
}

fn substitute_atom_opaques(
    ctx: &TypeCtx,
    atom: &AtomKind,
    current_module: &ModuleRef,
    memo: &mut HashMap<Type, Type>,
    visiting: &mut HashSet<TypeRef>,
    depth: u32,
) -> AtomKind {
    use AtomKind as A;
    let rec = |ctx: &TypeCtx,
               e: Type,
               memo: &mut HashMap<Type, Type>,
               visiting: &mut HashSet<TypeRef>| {
        substitute_opaques_inner(ctx, e, current_module, memo, visiting, depth)
    };
    match atom {
        A::Tuple(elems) => A::Tuple(elems.iter().map(|e| rec(ctx, *e, memo, visiting)).collect()),
        A::Cons(h, t) => A::Cons(rec(ctx, *h, memo, visiting), rec(ctx, *t, memo, visiting)),
        A::ProperList(e) => A::ProperList(rec(ctx, *e, memo, visiting)),
        A::ImproperList(il) => A::ImproperList(ImproperListAtom::new(
            rec(ctx, il.head(), memo, visiting),
            rec(ctx, il.term(), memo, visiting),
        )),
        A::Function(domain, range) => A::Function(
            domain
                .iter()
                .map(|d| rec(ctx, *d, memo, visiting))
                .collect(),
            rec(ctx, *range, memo, visiting),
        ),
        A::FunctionAnyArity(range) => A::FunctionAnyArity(rec(ctx, *range, memo, visiting)),
        A::Map(shape) => A::Map(MapShape {
            required: shape
                .required
                .iter()
                .map(|(k, v)| (rec(ctx, *k, memo, visiting), rec(ctx, *v, memo, visiting)))
                .collect(),
            optional: shape
                .optional
                .iter()
                .map(|(k, v)| (rec(ctx, *k, memo, visiting), rec(ctx, *v, memo, visiting)))
                .collect(),
            rest: shape
                .rest
                .map(|(k, v)| (rec(ctx, k, memo, visiting), rec(ctx, v, memo, visiting))),
        }),
        A::UserType(r, args) => A::UserType(
            r.clone(),
            args.iter().map(|a| rec(ctx, *a, memo, visiting)).collect(),
        ),
        A::Opaque(r, args) => A::Opaque(
            r.clone(),
            args.iter().map(|a| rec(ctx, *a, memo, visiting)).collect(),
        ),
        other => other.clone(),
    }
}
