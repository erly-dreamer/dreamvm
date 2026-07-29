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

            let new_atom = substitute_atom_if_changed(ctx, &atom, subst, memo);
            if new_atom.is_none() && new_in == if_in && new_out == if_out {
                t
            } else {
                mk_branch(ctx, new_atom.unwrap_or(atom), new_in, new_out)
            }
        }
    };

    memo.insert(t, result);
    result
}

/// Return a rebuilt atom only when at least one embedded type changes.
///
/// `None` lets the caller retain the original interned branch handle when
/// its children are also unchanged. This is deliberately local to parameter
/// substitution: the other BDD walkers have different rebuilding contracts
/// and do not need a general copy-on-write abstraction.
fn substitute_atom_if_changed(
    ctx: &TypeCtx,
    atom: &AtomKind,
    subst: &HashMap<ParamId, Type>,
    memo: &mut HashMap<Type, Type>,
) -> Option<AtomKind> {
    use AtomKind as A;
    match atom {
        A::Tuple(elems) => substitute_slice_if_changed(elems, |element| {
            substitute_inner(ctx, element, subst, memo)
        })
        .map(A::Tuple),
        A::Cons(head, tail) => {
            let new_head = substitute_inner(ctx, *head, subst, memo);
            let new_tail = substitute_inner(ctx, *tail, subst, memo);
            (new_head != *head || new_tail != *tail).then_some(A::Cons(new_head, new_tail))
        }
        A::ProperList(element) => {
            let new_element = substitute_inner(ctx, *element, subst, memo);
            (new_element != *element).then_some(A::ProperList(new_element))
        }
        A::ImproperList(list) => {
            let new_head = substitute_inner(ctx, list.head(), subst, memo);
            let new_term = substitute_inner(ctx, list.term(), subst, memo);
            (new_head != list.head() || new_term != list.term())
                .then_some(A::ImproperList(ImproperListAtom::new(new_head, new_term)))
        }
        A::Function(domain, range) => {
            let new_domain = substitute_slice_if_changed(domain, |argument| {
                substitute_inner(ctx, argument, subst, memo)
            });
            let new_range = substitute_inner(ctx, *range, subst, memo);
            if new_domain.is_none() && new_range == *range {
                None
            } else {
                Some(A::Function(
                    new_domain.unwrap_or_else(|| domain.clone()),
                    new_range,
                ))
            }
        }
        A::FunctionAnyArity(range) => {
            let new_range = substitute_inner(ctx, *range, subst, memo);
            (new_range != *range).then_some(A::FunctionAnyArity(new_range))
        }
        A::Map(shape) => substitute_map_shape_if_changed(ctx, shape, subst, memo).map(A::Map),
        A::UserType(type_ref, args) => substitute_slice_if_changed(args, |argument| {
            substitute_inner(ctx, argument, subst, memo)
        })
        .map(|args| A::UserType(type_ref.clone(), args.into())),
        A::Opaque(type_ref, args) => substitute_slice_if_changed(args, |argument| {
            substitute_inner(ctx, argument, subst, memo)
        })
        .map(|args| A::Opaque(type_ref.clone(), args.into())),
        // Atoms with no embedded types cannot change.
        _ => None,
    }
}

/// Apply `substitute` in order and allocate only after the first change.
fn substitute_slice_if_changed<T, F>(values: &[T], mut substitute: F) -> Option<Vec<T>>
where
    T: Copy + PartialEq,
    F: FnMut(T) -> T,
{
    for (index, value) in values.iter().copied().enumerate() {
        let substituted = substitute(value);
        if substituted != value {
            let mut rebuilt = Vec::with_capacity(values.len());
            rebuilt.extend_from_slice(&values[..index]);
            rebuilt.push(substituted);
            rebuilt.extend(values[index + 1..].iter().copied().map(&mut substitute));
            return Some(rebuilt);
        }
    }
    None
}

fn substitute_map_shape_if_changed(
    ctx: &TypeCtx,
    shape: &MapShape,
    subst: &HashMap<ParamId, Type>,
    memo: &mut HashMap<Type, Type>,
) -> Option<MapShape> {
    let mut substitute_entry = |(key, value)| {
        (
            substitute_inner(ctx, key, subst, memo),
            substitute_inner(ctx, value, subst, memo),
        )
    };
    let required = substitute_slice_if_changed(&shape.required, &mut substitute_entry);
    let optional = substitute_slice_if_changed(&shape.optional, &mut substitute_entry);
    let rest = shape.rest.map(&mut substitute_entry);

    if required.is_none() && optional.is_none() && rest == shape.rest {
        None
    } else {
        Some(MapShape {
            required: required.unwrap_or_else(|| shape.required.clone()),
            optional: optional.unwrap_or_else(|| shape.optional.clone()),
            rest,
        })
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
            args.iter()
                .map(|a| rec(ctx, *a, memo, visiting))
                .collect::<Vec<_>>()
                .into(),
        ),
        A::Opaque(r, args) => A::Opaque(
            r.clone(),
            args.iter()
                .map(|a| rec(ctx, *a, memo, visiting))
                .collect::<Vec<_>>()
                .into(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use erly_symbols::Atom;
    use proptest::prelude::*;

    fn type_ref(name: &str) -> TypeRef {
        TypeRef::new(ModuleRef::erlang("substitution_test"), Atom::known(name), 1)
    }

    /// Every AtomKind variant that embeds one or more `Type` handles.
    fn compound_atoms(ctx: &TypeCtx, child: Type) -> Vec<(&'static str, AtomKind)> {
        let key = ctx.atom_lit(Atom::known("key"));
        let optional_key = ctx.atom_lit(Atom::known("optional_key"));
        let tail = ctx.empty_list();
        let concrete = ctx.integer();
        vec![
            ("tuple", AtomKind::Tuple(vec![concrete, child])),
            ("cons", AtomKind::Cons(child, tail)),
            ("proper_list", AtomKind::ProperList(child)),
            (
                "improper_list",
                AtomKind::ImproperList(ImproperListAtom::new(child, tail)),
            ),
            (
                "map",
                AtomKind::Map(MapShape {
                    required: vec![(key, child), (child, concrete)],
                    optional: vec![(optional_key, child), (child, concrete)],
                    rest: Some((child, child)),
                }),
            ),
            ("function", AtomKind::Function(vec![concrete, child], child)),
            ("function_any_arity", AtomKind::FunctionAnyArity(child)),
            (
                "user_type",
                AtomKind::UserType(type_ref("user"), vec![concrete, child].into()),
            ),
            (
                "opaque",
                AtomKind::Opaque(type_ref("opaque"), vec![concrete, child].into()),
            ),
        ]
    }

    fn replacement(ctx: &TypeCtx, case: u8) -> Type {
        match case % 5 {
            0 => ctx.integer(),
            1 => ctx.atom_any(),
            2 => ctx.binary(),
            3 => ctx.tuple(vec![ctx.integer(), ctx.atom_any()]),
            _ => ctx.union(vec![ctx.integer(), ctx.atom_any()]),
        }
    }

    proptest! {
        #[test]
        fn copy_on_change_matches_always_rebuilding_reference_for_every_compound_atom(
            replacement_case in any::<u8>(),
            matching_parameter in any::<bool>(),
        ) {
            let ctx = TypeCtx::new();
            let child = ctx.param(0);
            let substituted = replacement(&ctx, replacement_case);
            let subst = [(
                if matching_parameter { ParamId(0) } else { ParamId(99) },
                substituted,
            )]
            .into_iter()
            .collect();

            let mut originals = Vec::new();
            for (name, atom) in compound_atoms(&ctx, child) {
                let original = ctx.positive_atom(atom);
                originals.push(original);
                let expected = substitute_params_reference(&ctx, original, &subst);
                let actual = substitute_params(&ctx, original, &subst);
                prop_assert_eq!(
                    actual,
                    expected,
                    "{} diverged from the former always-rebuilding algorithm",
                    name
                );
            }
            let body = ctx.union(originals);
            prop_assert_eq!(
                substitute_params(&ctx, body, &subst),
                substitute_params_reference(&ctx, body, &subst),
                "shared compound BDD diverged from the former memoized walk"
            );
        }
    }

    #[test]
    fn unchanged_compound_atoms_do_not_request_rebuilds_and_keep_type_identity() {
        let ctx = TypeCtx::new();
        let child = ctx.param(0);
        let subst = [(ParamId(99), ctx.integer())].into_iter().collect();

        let mut originals = Vec::new();
        for (name, atom) in compound_atoms(&ctx, child) {
            let original = ctx.positive_atom(atom.clone());
            originals.push(original);
            let mut memo = HashMap::new();
            assert!(
                substitute_atom_if_changed(&ctx, &atom, &subst, &mut memo).is_none(),
                "{name} allocated a replacement atom without a changed child"
            );
            assert_eq!(
                substitute_params(&ctx, original, &subst),
                original,
                "{name} lost its original interned Type identity"
            );
        }
        let body = ctx.union(originals);
        assert_eq!(
            substitute_params(&ctx, body, &subst),
            body,
            "an unchanged shared compound BDD lost its root identity"
        );
    }

    #[test]
    fn changed_compound_atoms_replace_children_without_reordering() {
        let ctx = TypeCtx::new();
        let child = ctx.param(0);
        let replacement = ctx.binary();
        let subst = [(ParamId(0), replacement)].into_iter().collect();
        let originals = compound_atoms(&ctx, child);
        let expected = compound_atoms(&ctx, replacement);
        let mut original_types = Vec::new();
        let mut expected_types = Vec::new();

        for ((name, original), (expected_name, expected)) in originals.into_iter().zip(expected) {
            assert_eq!(name, expected_name);
            let original = ctx.positive_atom(original);
            let expected = ctx.positive_atom(expected);
            original_types.push(original);
            expected_types.push(expected);
            assert_eq!(
                substitute_params(&ctx, original, &subst),
                expected,
                "{name} did not preserve compound ordering during substitution"
            );
        }
        assert_eq!(
            substitute_params(&ctx, ctx.union(original_types), &subst),
            ctx.union(expected_types),
            "changed children diverged in a shared compound BDD"
        );
    }

    /// The former implementation, retained in tests as the semantic oracle:
    /// every compound atom is rebuilt even when its children are unchanged.
    fn substitute_params_reference(ctx: &TypeCtx, t: Type, subst: &HashMap<ParamId, Type>) -> Type {
        if subst.is_empty() {
            return t;
        }
        reference_inner(ctx, t, subst, &mut HashMap::new())
    }

    fn reference_inner(
        ctx: &TypeCtx,
        t: Type,
        subst: &HashMap<ParamId, Type>,
        memo: &mut HashMap<Type, Type>,
    ) -> Type {
        if let Some(value) = memo.get(&t) {
            return *value;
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
                let new_in = reference_inner(ctx, if_in, subst, memo);
                let new_out = reference_inner(ctx, if_out, subst, memo);
                if let AtomKind::Param(parameter) = &atom
                    && let Some(replacement) = subst.get(parameter).copied()
                {
                    let in_branch = bdd_and(ctx, replacement, new_in);
                    let out_branch = bdd_and(ctx, bdd_not(ctx, replacement), new_out);
                    let result = bdd_or(ctx, in_branch, out_branch);
                    memo.insert(t, result);
                    return result;
                }
                mk_branch(
                    ctx,
                    reference_atom(ctx, &atom, subst, memo),
                    new_in,
                    new_out,
                )
            }
        };
        memo.insert(t, result);
        result
    }

    fn reference_atom(
        ctx: &TypeCtx,
        atom: &AtomKind,
        subst: &HashMap<ParamId, Type>,
        memo: &mut HashMap<Type, Type>,
    ) -> AtomKind {
        use AtomKind as A;
        let rec = |child, memo: &mut HashMap<Type, Type>| reference_inner(ctx, child, subst, memo);
        match atom {
            A::Tuple(elements) => {
                A::Tuple(elements.iter().map(|child| rec(*child, memo)).collect())
            }
            A::Cons(head, tail) => A::Cons(rec(*head, memo), rec(*tail, memo)),
            A::ProperList(element) => A::ProperList(rec(*element, memo)),
            A::ImproperList(list) => A::ImproperList(ImproperListAtom::new(
                rec(list.head(), memo),
                rec(list.term(), memo),
            )),
            A::Function(domain, range) => A::Function(
                domain.iter().map(|argument| rec(*argument, memo)).collect(),
                rec(*range, memo),
            ),
            A::FunctionAnyArity(range) => A::FunctionAnyArity(rec(*range, memo)),
            A::Map(shape) => A::Map(MapShape {
                required: shape
                    .required
                    .iter()
                    .map(|(key, value)| (rec(*key, memo), rec(*value, memo)))
                    .collect(),
                optional: shape
                    .optional
                    .iter()
                    .map(|(key, value)| (rec(*key, memo), rec(*value, memo)))
                    .collect(),
                rest: shape
                    .rest
                    .map(|(key, value)| (rec(key, memo), rec(value, memo))),
            }),
            A::UserType(type_ref, args) => A::UserType(
                type_ref.clone(),
                args.iter()
                    .map(|argument| rec(*argument, memo))
                    .collect::<Vec<_>>()
                    .into(),
            ),
            A::Opaque(type_ref, args) => A::Opaque(
                type_ref.clone(),
                args.iter()
                    .map(|argument| rec(*argument, memo))
                    .collect::<Vec<_>>()
                    .into(),
            ),
            other => other.clone(),
        }
    }
}
